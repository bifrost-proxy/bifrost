"""Browser protocol tests against the temporary family Admin listener."""
import json
import urllib.request
import urllib.error
from concurrent.futures import ThreadPoolExecutor

from plugin_records import URL, cli


class Browser:
    def __init__(self):
        self.origin = URL.split("/_bifrost")[0]
        self.cookie = ""
        self.sid = ""
        self.http = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def send(self, command, *, member="", headers=None, status=200, **fields):
        with self.http.open(self.origin + "/_bifrost/api/security/csrf", timeout=8) as r:
            csrf = json.load(r)["csrf_token"]
        meta = {"Origin": self.origin, "Content-Type": "application/json",
                "Sec-Fetch-Site": "same-origin", "X-Bifrost-CSRF": csrf}
        if member:
            meta["X-Bifrost-Plugin"] = member
        if self.cookie:
            meta["Cookie"] = self.cookie
            meta["X-Bifrost-App-Session"] = self.sid
        meta.update(headers or {})
        body = {"plugin": "family", "request": {"command": command, **fields}}
        req = urllib.request.Request(URL + "/app", json.dumps(body).encode(), meta)
        try:
            res = self.http.open(req, timeout=12)
        except urllib.error.HTTPError as e:
            assert e.code == status, (command, e.code, status)
            return
        with res:
            assert res.status == status, (command, res.status, status)
            result = json.load(res)
            if command in ("login", "claim"):
                cookie = res.headers["Set-Cookie"]
                assert "HttpOnly" in cookie and "SameSite=Strict" in cookie
                assert "Path=/_bifrost/api/plugins/app;" in cookie
                assert set(result) == {"id", "instance", "expires"}
                self.cookie, self.sid = cookie.split(";")[0], result["id"]
            return result


def sessions(parent, child):
    home = {"instance": "home"}
    owner = Browser()
    owner.send("login", member=parent, **home)
    for bad in [{"Origin": "https://unrelated.invalid"}, {"X-Bifrost-CSRF": "bad"},
                {"Sec-Fetch-Site": "cross-site"}, {"X-Bifrost-App-Session": "wrong"}]:
        owner.send("devices", headers=bad, status=403, **home)
    cli("space", "assign", "demo", "guest", "child")
    eligible = owner.send("devices", **home)
    assert eligible["parent"] and "guest" in eligible["members"]
    assert "childA" not in eligible["members"]
    owner.send("invite", subject="childA", status=403, **home)
    own = Browser()
    own.send("login", member=child, **home)
    # Two concurrent logins compete for the eighth slot. Neither a full
    # member budget nor a cookie rotation may lock out the parent.
    peers = [Browser() for _ in range(6)]
    for peer in peers:
        peer.send("login", member=child, **home)

    def login_last(_):
        browser = Browser()
        try:
            browser.send("login", member=child, **home)
        except AssertionError as failure:
            assert failure.args == (("login", 400, 200),)
            return None
        return browser

    with ThreadPoolExecutor(max_workers=2) as pool:
        winner, = [b for b in pool.map(login_last, range(2)) if b]
    own.send("login", member=child, **home)
    Browser().send("login", member=child, status=400, **home)
    owner.send("login", member=parent, **home)
    winner.send("logout")
    replacement = Browser()
    replacement.send("login", member=child, **home)
    for peer in [*peers, replacement]:
        peer.send("logout")
    own.send("invite", subject="guest", status=403, **home)
    own.send("invoke", operation={"op": "audit"}, status=403)
    old = owner.send("invite", subject="guest", **home)
    code = owner.send("invite", subject="guest", **home)["code"]
    Browser().send("claim", code=old["code"], status=403, **home)
    Browser().send("claim", code=code, instance="wrong", status=403)

    def redeem(_):
        browser = Browser()
        try:
            browser.send("claim", code=code, **home)
        except AssertionError as error:
            assert error.args[0] == ("claim", 403, 200)
            return None
        return browser

    with ThreadPoolExecutor(2) as pool:
        active, = filter(None, pool.map(redeem, range(2)))
    assert active.send("resume")["id"] == active.sid
    granted = active.send("invoke", operation={"op": "list"})["instances"]
    assert [x["id"] for x in granted] == ["home"]
    view = {"op": "view", "instance": "home", "view": "report"}
    rows = active.send("invoke", operation=view)["output"]["tree"]["children"][-1]["rows"]
    assert rows == []
    active.send("invite", subject="guest", status=403, **home)
    item, = [d for d in owner.send("devices", **home)["devices"] if d["subject"] == "guest"]
    owner.send("revoke", id=item["id"], **home)
    active.send("invoke", operation=view, status=403)
    active.send("resume", status=403)
    own.send("logout")
    own.send("resume", status=403)
    owner.send("logout")
