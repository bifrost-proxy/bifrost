"""One synthetic household, two providers, no IM or system scheduler."""

import json
import sqlite3
from contextlib import closing
import urllib.error
from concurrent.futures import ThreadPoolExecutor

from plugin_records import DATA, api, cli, mcp

assert DATA.name.startswith(".bifrost-e2e-family.")


def setup():
    for role, permissions in [
        ("parent", "browse,redeem,manage,review"),
        ("child", "browse,redeem"),
    ]:
        cli("space", "role", "demo", role, "family", "--permissions", permissions)
        for suffix in ("A", "B"):
            cli("space", "assign", "demo", role + suffix, role)

    def bind(subject, provider="test"):
        ticket = cli("space", "bind", "demo", subject, "--provider", provider,
                     "--member", subject)
        return cli("space", "confirm", ticket["challenge"])["token"]

    return (bind("parentA"), bind("parentA", "other"), bind("parentB"),
            bind("childA"), bind("childB"))


def run(action, params=None, key=None):
    body = dict(op="run", instance="home", action=action, input=params or {})
    if key:
        body["key"] = key
    return body


def flow(command, **args):
    return dict(op="approval", instance="home", command=command, **args)


def summary(token):
    return api(run("summary"), token)["output"]


def denied(body, token):
    try:
        api(body, token)
    except urllib.error.HTTPError as error:
        assert error.code in (400, 403, 409), error.code
        return
    raise AssertionError("operation should have been rejected")


def exercise():
    from plugin_browser import sessions
    parent, alternate, reviewer, child, sibling = setup()
    sessions(parent, child)
    describe = dict(op="describe", instance="home")
    member = api(describe, child)["member"]
    report = dict(op="view", instance="home", view="report")
    assert api(report, child)["output"]["tree"]["children"][-1]["rows"] == []
    denied({**report, "member": member}, parent)
    denied({**report, "view": "cards"}, child)
    assert member != api(describe, sibling)["member"]
    assert mcp(describe, alternate)["member"] == api(describe, parent)["member"]
    award = dict(member=member, units=5, note="Reading", private="Verified")
    denied(run("award", award, "fake"), child)
    result = cli("run", "home", "award", "--input", json.dumps(award),
                 "--key", "gift", token=parent)
    assert mcp(run("award", award, "gift"), alternate) == result
    assert summary(child)["mine"] == 5 and summary(sibling)["total"] == 0
    tree = cli("view", "home", "report", token=child)
    assert mcp(report, child) == tree
    assert tree["output"]["tree"]["children"][-1]["rows"] == [["Reading", "+5"]]
    assert "Verified" not in json.dumps(tree)
    assert "Reading" not in json.dumps(api(report, sibling))
    assert "private" not in summary(child)["rows"][0]
    assert summary(parent)["rows"][0]["private"] == "Verified"
    spend = dict(units=2, note="Story time")
    for op in ("debit", "refund"):
        denied(run(op, spend, "direct"), parent)
        denied(run(op, spend, "direct"), child)
    args = dict(action="debit", input=spend)
    denied(flow("request", key="fake", action="debit", input={**spend, "member":member}), sibling)
    denied(flow("request", key="negative", action="debit", input=dict(units=-1, note="x")), child)
    api(run("award", {**award, "member":api(describe, parent)["member"]}, "own"), parent)
    own = api(flow("request", key="self-request", **args), parent)
    denied(flow("approve", id=own["id"]), alternate)
    api(flow("cancel", id=own["id"]), parent)
    for decision, actor in (("reject", reviewer), ("cancel", child)):
        req = api(flow("request", key=decision, **args), child)
        api(flow(decision, id=req["id"]), actor)
        denied(flow("execute", id=req["id"]), child)
        assert summary(child)["mine"] == 5

    # Simulate expiry only in this disposable fixture, without waiting ten minutes.
    expired = api(flow("request", key="elapsed", **args), child)["id"]
    uri = (DATA / "plugins.sqlite3").as_uri() + "?mode=rw"
    with closing(sqlite3.connect(uri, uri=True)) as db, db:
        assert db.execute(
            "UPDATE approval_requests SET doc=json_set(doc,'$.expires',0) WHERE id=?",
            (expired,),
        ).rowcount == 1
    denied(flow("approve", id=expired), reviewer)
    assert next(t for t in api(flow("list"), child) if t["id"] == expired)["status"] == "expired"
    assert summary(child)["mine"] == 5
    request = flow("request", key="story", **args)
    assert api({**request, "command":"preview"}, child)["status"] == "preview"
    rid = cli("approval", "request", "home", "debit", "--input", json.dumps(spend),
              "--key", "story", token=child)["id"]
    assert mcp(request, child)["id"] == rid
    denied(flow("approve", id=rid), sibling)
    mcp(flow("approve", id=rid), reviewer)
    assert summary(child)["mine"] == 5
    denied(flow("execute", id=rid), parent)
    for command, token, expected in (("execute", child, 3), ("undo", reviewer, 5)):
        if command == "undo":
            denied(flow(command, id=rid), child)
        body = flow(command, id=rid)
        def attempt(_):
            try:
                return api(body, token)
            except urllib.error.HTTPError as error:
                assert error.code in (400, 409)
        with ThreadPoolExecutor(max_workers=2) as pool:
            assert any(list(pool.map(attempt, range(2))))
        assert summary(child)["mine"] == expected
        assert api(report, child)["output"]["tree"]["children"][1]["items"][0]["value"] == str(expected)
    assert [r["delta"] for r in summary(child)["rows"]] == [2, -2, 5]
    assert summary(sibling)["total"] == 0
    assert not any(t["id"] == rid for t in api(flow("list"), sibling))
    pending = api(flow("request", key="pending", **args), child)
    api(flow("approve", id=pending["id"]), reviewer)
    cli("space", "override", "demo", "childA", "home", "--permissions", "browse")
    denied(flow("execute", id=pending["id"]), child)
    assert summary(child)["mine"] == 5
    assert [a["id"] for a in api(describe, child)["actions"]] == ["summary", "report"]
    denied(flow("execute", id=rid), child)
    cli("space", "override", "demo", "parentA", "home", "--permissions", "browse")
    denied(run("award", award, "gift"), alternate)
    assert "Verified" not in json.dumps(summary(parent))


if __name__ == "__main__":
    exercise()
