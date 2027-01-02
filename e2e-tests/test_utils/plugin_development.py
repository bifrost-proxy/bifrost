"""Synthetic development, isolation and renderer checks. No channel sends."""

import base64
import json
import subprocess
import urllib.request

from plugin_records import BIN, DATA, PORT, api, cli, mcp

assert DATA.name.startswith(".bifrost-e2e-family.")


def matrix():
    registry = cli("dev", "components")
    assert registry["version"] == 1
    assert mcp(dict(op="components", name="Plot", channel="svg")) == cli(
        "dev", "components", "Plot", "--channel", "svg"
    )
    for row in registry["components"]:
        if row["surface"] != "tree":
            continue
        children = [row["example"]]
        if row["name"] == "Rule":
            children.append(dict(type="Text", style="body", text="Book"))
        request = urllib.request.Request(
            f"http://127.0.0.1:{PORT}/_bifrost/api/im-gateway/view-preview",
            data=json.dumps(dict(version=1, view=dict(
                type="Tree", title="Reading", children=children
            ))).encode(),
            headers={"Content-Type": "application/json"},
        )
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
            request, timeout=20
        ) as response:
            result = json.load(response)
        assert result["web"]["tree"]["children"][0]["type"] == row["name"]
        assert result["text"].strip() != "Reading"
        card = bool(result["feishu"]) and not result["feishu_warnings"]
        assert card == (row["support"]["feishu"] == "conditional"), row["name"]
        if result["images"]:
            assert base64.b64decode(result["images"][0]).startswith(b"\x89PNG")
        print(row["name"], "PNG:", result["image_status"], "card:", card, "text: ok")


def trial():
    directory = DATA / "reading"
    cli("dev", "new", str(directory), "--id", "reading", "--request",
        "记录本人阅读书名、分钟和总时长，提供手记和报表")
    checked = cli("dev", "check", str(directory))
    assert checked["pairs"] == [dict(react="journal", tree="report", query="summary")]
    # CLI checks and direct installation must enforce the same collection scope.
    manifest = directory / "manifest.json"
    source = manifest.read_text()
    try:
        for scope in ({}, {"shared": False}, {"shared": True, "policy": None},
                      {"shared": True, "policy": "existing"}):
            package = json.loads(source)
            sessions = package["collections"]["sessions"]
            policy = sessions.pop("policy")
            sessions.update(scope)
            if sessions.get("policy") == "existing":
                sessions["policy"] = policy
            manifest.write_text(json.dumps(package))
            rejected = subprocess.run(
                [BIN, "-p", PORT, "plugin", "dev", "check", str(directory)],
                capture_output=True, timeout=20)
            assert rejected.returncode != 0
            api(dict(op="install", confirm_permissions=True, package=dict(
                manifest=package, script=(directory / "main.js").read_text(),
                react=(directory / "view.js").read_text())), status=400)
    finally:
        manifest.write_text(source)
    cases = directory / "tests.json"
    original = json.loads(cases.read_text())
    original[1]["expect"]["saved"] = False
    cases.write_text(json.dumps(original))
    bad = subprocess.run([BIN, "-p", PORT, "plugin", "dev", "test", str(directory)],
                         capture_output=True, timeout=20)
    assert bad.returncode != 0 and json.loads(bad.stdout)["case"] == 2
    original[1]["expect"]["saved"] = True
    cases.write_text(json.dumps(original))
    report = cli("dev", "test", str(directory))
    assert report["isolated"] and report["passed"] == 3
    assert report["reports"][0]["analysis"]["components"] == ["Metrics", "Table"]
    cli("install", str(directory))
    assert checked["digest"] == report["digest"] == cli("history", "reading")["digest"]
    cli("create", "reading", "desk", "--space", "reading")

    def member(name, permissions):
        return cli("mount", "desk", "--provider", "sample", "--member", name,
                   "--permissions", permissions)

    grant = member("reader", "browse,log")
    alice = grant["token"]
    bob = member("other", "browse")["token"]
    write = dict(op="run", action="record", instance="desk", key="first",
                 input=dict(book="North Star", minutes=15))
    assert api(write, alice) == mcp(write, alice)
    query = dict(op="view", instance="desk", view="journal")
    paired = mcp(query, alice)
    direct = cli("view", "desk", "report", token=alice)
    assert paired["output"] == direct["output"] and paired["revision"] == 1
    assert paired["output"]["tree"]["children"][1]["rows"] == [["North Star", "15"]]
    assert api(query, bob)["output"]["tree"]["children"][1]["rows"] == []
    api(write, bob, status=403)
    api({**query, "generation": "stale"}, alice, status=409)
    cli("unmount", grant["mount"])
    api(query, alice, status=403)
    print("Reading log: diagnostics, repair, paired view, isolation and revocation passed")


if __name__ == "__main__":
    matrix()
    trial()
