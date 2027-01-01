"""Run against the isolated plugin services only, using its temporary owner."""

import concurrent.futures
import json
import os
import sqlite3
import subprocess
import urllib.error
import urllib.request
from pathlib import Path

BIN = os.environ["BIFROST_BIN"]
PORT = os.environ["BIFROST_PLUGIN_PORT"]
DATA = Path(os.environ["BIFROST_DATA_DIR"])
OWNER = os.environ["BIFROST_PLUGIN_TOKEN"]
assert PORT != "9900" and DATA.name.startswith((".bifrost-e2e-studio.", ".bifrost-e2e-family."))
URL = "http://127.0.0.1:" + PORT + "/_bifrost/api/plugins"


def cli(*commands, token=OWNER):
    result = subprocess.run(
        [BIN, "-p", PORT, "plugin", *commands, "--json"],
        env=dict(os.environ, BIFROST_PLUGIN_TOKEN=token),
        capture_output=True,
        timeout=25,
        check=True,
    )
    return json.loads(result.stdout)


def api(body, token=OWNER, status=200):
    request = urllib.request.Request(
        URL,
        data=json.dumps(body).encode(),
        headers={"X-Bifrost-Plugin": token, "Content-Type": "application/json"},
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(request, timeout=15) as response:
            assert status == response.status
            return json.load(response)
    except urllib.error.HTTPError as error:
        if error.code != status:
            raise
        return None


def invoke(action, params, key=None):
    body = {"op": "run", "action": action, "instance": "first", "input": params}
    if key:
        body["key"] = key
    return body


def mcp(body, token=OWNER):
    call = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "plugin", "arguments": body},
    }
    response = subprocess.run(
        [BIN, "mcp"],
        env=dict(os.environ, BIFROST_PLUGIN_TOKEN=token),
        capture_output=True,
        input=json.dumps(call).encode() + b"\n",
        check=True,
        timeout=20,
    )
    result = json.loads(response.stdout)["result"]
    assert not result.get("isError")
    return json.loads(result["content"][0]["text"])


def records():
    assert cli("records", "first")["ledger"]["indexes"] == ["kind", "color"]
    note = "sample" * 160
    for i in range(4):
        body = invoke("supply", {"count": 48, "note": note}, "batch-" + str(i))
        receipt = api(body)
        assert receipt["output"]["balance"] == 1 + 48 * (i + 1)
        assert api(body) == receipt
    assert mcp(body) == receipt
    assert (
        cli(
            "run",
            "first",
            "supply",
            "--input",
            json.dumps(body["input"]),
            "--key",
            body["key"],
        )
        == receipt
    )
    with sqlite3.connect(
        (DATA / "plugins.sqlite3").as_uri() + "?mode=ro", uri=True
    ) as db:
        size = db.execute(
            "SELECT sum(length(doc)) FROM record_rows WHERE instance='first'"
        ).fetchone()[0]
        assert size > 128 * 1024
    cursor = 0
    ids = set()
    while True:
        page = api(invoke("history", {"after": cursor, "limit": 100}))["output"]
        for entry in page["rows"]:
            assert entry["id"] not in ids
            ids.add(entry["id"])
        cursor = page["next"]
        if not cursor:
            break
    assert len(ids) == 193

    def spend(i):
        proposal = invoke("redeem", {"units": 193}, "spend-" + str(i))
        try:
            return api(proposal)
        except urllib.error.HTTPError as error:
            assert error.code in (400, 409)
            return None

    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        results = list(pool.map(spend, range(6)))
    assert sum(bool(r) for r in results) == 1
    assert api(invoke("palette", {}))["output"]["balance"] == 0
    assert (
        cli("run", "second", "history", "--input", '{"after":0,"limit":10}')["output"][
            "rows"
        ]
        == []
    )
    print("Ledger bytes", size, "records", len(ids), "single redemption confirmed")


if __name__ == "__main__":
    records()
