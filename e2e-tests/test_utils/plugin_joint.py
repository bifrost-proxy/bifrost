"""Cross-component assertions for the local, test-owned Studio instance."""

import json
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from plugin_records import DATA, api, cli, invoke, mcp


def test_db():
    # Only the disposable Studio fixture may simulate a lost worker lease.
    if not DATA.name.startswith(".bifrost-e2e-studio."):
        raise RuntimeError("test directory required")
    return sqlite3.connect((DATA / "plugins.sqlite3").as_uri() + "?mode=rw", uri=True)


def member(subject, provider):
    binding = cli(
        "space", "bind", "blue", subject, "--provider", provider, "--member", "guest"
    )
    return cli("space", "confirm", binding["challenge"])


def bind_and_write():
    cli("space", "role", "blue", "editor", "studio", "--permissions", "browse,paint")
    for subject in ("alice", "bob"):
        cli("space", "assign", "blue", subject, "editor")
    a, b, c = (
        member("alice", "chat-a"),
        member("alice", "chat-b"),
        member("bob", "chat-c"),
    )
    body = invoke("paint", {"name": "Rose", "color": "#D64567"}, "sample-cross-origin")
    assert len(cli("skills", "first", token=a["token"])["skills"]) == 2
    guide = cli("skills", "first", "--path", "skills/SKILL.md", token=b["token"])
    assert guide["untrusted"] and "palette" in guide["content"]
    receipt = cli(
        "run",
        "first",
        "paint",
        "--input",
        json.dumps(body["input"]),
        "--key",
        body["key"],
        token=a["token"],
    )
    assert mcp(body, token=b["token"]) == receipt
    assert api(body, b["token"]) == receipt
    another = api(body, c["token"])
    assert another["revision"] == receipt["revision"] + 1
    assert another["output"]["total"] == receipt["output"]["total"] + 1
    api({**body, "instance": "second"}, a["token"], status=403)
    cli("space", "unbind", a["binding"])
    api(body, a["token"], status=403)
    assert api(body, b["token"]) == receipt
    print(
        "Cross-provider receipts, separate members, cross-space denial and revocation passed"
    )
    return b, c


def wait_for_total(expected):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        current = api(invoke("palette", {}))["output"]["total"]
        if current == expected:
            return
        assert current < expected
        time.sleep(0.2)
    raise AssertionError("studio event did not settle")


def event():
    confirmation = cli("jobs", "preview", "first", "swatchEvent")["confirm"]
    cli("jobs", "grant", "first", "swatchEvent", "--confirm", confirmation)
    cli("events", "subscribe", "first", "swatch.added", "onSwatch")
    before = api(invoke("palette", {}))["output"]["total"]
    request = invoke("announce", {"name": "Opal", "color": "#20A07A"}, "event-once")
    result = api(request)
    assert len(result["jobs"]) == 1
    mcp(request, denied=True)
    assert api(request) == result
    wait_for_total(before + 1)
    assert cli("jobs", "show", "first", result["jobs"][0])
    print("Atomic event outbox and replay passed")
    # Simulate interruption between claiming the next ticket and executing it.
    # The real worker should see only an expired lease after service restart.
    with test_db() as db:
        db.execute("""CREATE TRIGGER interrupt_delivery AFTER INSERT ON async_jobs
            WHEN NEW.instance='first' BEGIN
            UPDATE async_jobs SET status='running', lease='stopped', attempts=1,
                ready=ready+3600 WHERE id=NEW.id;
            END""")
    pending = invoke("announce", {"name": "Clay", "color": "#BE674C"}, "resume-once")
    queued = api(pending)
    assert cli("jobs", "show", "first", queued["jobs"][0])["status"] == "running"
    assert api(invoke("palette", {}))["output"]["total"] == before + 1
    return request, result, pending, queued, before + 2


def expire_lease():
    with test_db() as db:
        db.execute("DROP TRIGGER interrupt_delivery")
        assert (
            db.execute(
                "UPDATE async_jobs SET ready=0 WHERE lease='stopped' AND status='running'"
            ).rowcount
            == 1
        )


def verify_after_restart():
    stored = json.loads((DATA / "event-check.json").read_text())
    request, result, pending, queued, total = stored
    assert api(pending) == queued
    wait_for_total(total)
    detail = cli("jobs", "show", "first", queued["jobs"][0])
    assert detail["status"] == "succeeded" and detail["attempts"] == 2
    assert api(request) == result
    time.sleep(1)
    assert api(invoke("palette", {}))["output"]["total"] == total
    print("Restart, replay and single effect passed")


def upgrades(b, c):
    state = api(invoke("palette", {}))["output"]
    old = cli("history", "studio")
    backup = cli("backup", "studio")
    old_after_backup = cli("history", "studio")
    with tempfile.TemporaryDirectory(dir=DATA) as directory:
        package = Path(directory) / "studio"
        subprocess.run(
            ["bash", "examples/plugins/lifecycle/upgrade.sh", str(package)], check=True
        )
        manifest = package / "manifest.json"
        good = json.loads(manifest.read_text())
        manifest.write_text(json.dumps({**good, "migrations": []}))
        try:
            cli("install", str(package), "--replace-digest", old["digest"])
        except subprocess.CalledProcessError:
            assert cli("history", "studio") == old_after_backup
            assert api(invoke("palette", {}), b["token"])["output"] == state
        else:
            raise AssertionError("missing migration accepted")
        manifest.write_text(json.dumps(good))
        cli("install", str(package), "--replace-digest", old["digest"])
    assert cli("describe", "first", token=b["token"])["version"] == "2.0.0"
    assert api(invoke("palette", {}), b["token"])["output"] == state
    api(invoke("paint", {"name": "After", "color": "#20A07A"}, "after"), c["token"])
    cli("space", "unbind", c["binding"])
    cli("rollback", "studio", "1.0.0")
    assert cli("describe", "first")["version"] == "1.0.0"
    assert api(invoke("palette", {}))["output"] == state
    api(invoke("palette", {}), c["token"], status=403)
    assert api(invoke("palette", {}), b["token"])["output"] == state
    cli("restore", "studio", backup["backup"])
    assert api(invoke("palette", {}))["output"] == state
    api(invoke("palette", {}), c["token"], status=403)
    print(
        "Data migration, retained permissions, rollback, restore and no grant resurrection passed"
    )


if __name__ == "__main__":
    if sys.argv[1] == "before":
        b, c = bind_and_write()
        upgrades(b, c)
        (DATA / "event-check.json").write_text(json.dumps(event()))
    elif sys.argv[1] == "stopped":
        expire_lease()
    else:
        verify_after_restart()
