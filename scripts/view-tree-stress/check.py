"""Replay synthetic trees against a disposable loopback Bifrost preview only."""
import argparse
import base64
import copy
import hashlib
import http.client
import json
import struct
import zlib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
DEFAULT = HERE.parents[1] / "target/view-preview/stress"
ENDPOINT = "/_bifrost/api/im-gateway/view-preview"
SWITCH = {"tabs", "carousel", "accordion"}


def encoded(data):
    return json.dumps(data, ensure_ascii=False, indent=2).encode()


def inputs(name):
    return json.loads((HERE / (name + ".json")).read_bytes())


def walk(nodes, active=False, depth=1):
    for n in nodes:
        yield depth, n
        children = n.get("children", [])
        if active and n.get("layout") in SWITCH:
            children = [children[n.get("active", 0)]]
        yield from walk(children, active, depth + 1)


def tree(*nodes):
    return dict(version=1, view=dict(type="Tree", title="Preview", children=list(nodes)))


class Client:
    def __init__(self, port):
        self.port = port
        self.headers = {"Content-Type": "application/json", "X-Client-Id": "view-tree-stress"}
        self.headers["X-Bifrost-CSRF"] = self.request("/_bifrost/api/security/csrf")["csrf_token"]

    def request(self, path, body=None, expected=200):
        con = http.client.HTTPConnection("127.0.0.1", self.port, timeout=60)
        try:
            con.request("POST" if body is not None else "GET", path, body, self.headers)
            response = con.getresponse()
            raw = response.read()
            assert response.status == expected, (path, response.status, raw[:100])
            return json.loads(raw)
        finally:
            con.close()

    def post(self, data, pages=None, expected=200):
        url = ENDPOINT if pages is None else ENDPOINT + "?pages=" + str(pages)
        return self.request(url, encoded(data), expected)


def pages(result):
    return [base64.b64decode(b, validate=True) for b in result["images"]]


def dimensions(png):
    assert png[:8] == b"\x89PNG\r\n\x1a\n"
    w, h = struct.unpack_from(">II", png, 16)
    assert w == 2184 and 0 < h <= 7380
    return w, h


def export(dest, name, spec, result, count):
    assert result["image_status"] == "rendered", (name, result["image_status"])
    images = pages(result)
    assert len(images) == count and sum(map(len, images)) <= 12 * 1024**2
    (dest / (name + ".json")).write_bytes(encoded(spec))
    (dest / (name + ".txt")).write_text(result["text"], encoding="utf8")
    (dest / (name + ".reply.txt")).write_text(result["reply"], encoding="utf8")
    nodes = list(walk(spec["view"]["children"]))
    entry = dict(nodes=len(nodes), depth=max(d for d, _ in nodes),
                 image_status=result["image_status"], images=[])
    for i, image in enumerate(images, 1):
        filename = name + (f"-{i}" if count > 1 else "") + ".png"
        (dest / filename).write_bytes(image)
        entry["images"].append(dict(file=filename, size=dimensions(image), bytes=len(image),
                                    sha256=hashlib.sha256(image).hexdigest()))
    return entry


def samples(client, dest):
    data = {}
    for name, count, limit in [("single", 1, 1), ("all", 3, None)]:
        spec = inputs(name)
        result = client.post(spec, limit)
        data[name] = export(dest, name, spec, result, count)
        normalized = {"version": 1, "view": {"type": "Tree", **result["web"]["tree"]}}
        assert client.post(normalized, limit) == result
        print(name, data[name], flush=True)
    return data


def limits(client):
    spec = inputs("all")
    children = spec["view"]["children"]
    nodes = [n for _, n in walk(children)]
    assert len({n["layout"] for n in nodes if n["type"] == "Group"}) == 12
    assert len({n["style"] for n in nodes if n["type"] == "Text"}) == 14
    plots = [n for n in nodes if n["type"] == "Plot"]
    assert len(plots) == len({n["kind"] for n in plots}) == 9
    expected = client.post(spec)
    assert len(expected["images"]) == 3
    assert all(expected["text"].count(n["title"]) == 1 for n in plots)
    for pages_requested, status in [(0, "disabled"), (1, "page_limit"), (2, "page_limit")]:
        r = client.post(spec, pages_requested)
        assert r["image_status"] == status and not r["images"]
        for k in ("web", "text", "reply"):
            assert r[k] == expected[k]
    extra = copy.deepcopy(spec)
    extra["view"]["children"].append(dict(type="Picture", asset="lake", alt="额外图片"))
    over = client.post(extra)
    assert not over["images"] and over["image_status"] == "page_limit"
    assert "额外图片" in over["text"] and over["reply"] == expected["reply"]

    def text(s):
        return dict(type="Text", style="body", text=s)

    group = dict(type="Group", layout="stack", children=children)
    client.post(tree(group), expected=400)  # depth nine, including hidden children
    fields = [dict(type="Question", kind="input", label=f"Item{i:03}") for i in range(128)]
    result = client.post(tree(*fields))
    assert result["image_status"] == "interaction_only" and result["reply"].count("Item") == 128
    client.post(tree(*fields, text("last")), expected=400)
    client.post(tree(text("A" * 65536)), expected=413)
    client.post(spec, 4, 400)
    for layout in sorted(SWITCH):
        group = dict(type="Group", layout=layout, children=[text("ACTIVE"), text("HIDDEN")])
        a = client.post(tree(group))
        assert len(a["images"]) == 1 and "HIDDEN" not in a["text"] + a["reply"]
        group["active"] = 1
        b = client.post(tree(group))
        assert "ACTIVE" not in b["text"] + b["reply"] and "HIDDEN" in b["text"]
        assert len(b["images"]) == 1 and b["images"] != a["images"]
        group["children"][0] = text("https://invalid")
        client.post(tree(group), expected=400)
    small = inputs("single")
    a = client.post(small)
    assert "换路线" not in a["reply"] and "一起去" in a["reply"]
    with ThreadPoolExecutor(max_workers=2) as pool:
        one, three = pool.map(client.post, [small, spec])
    assert one == a and three == expected
    return dict(pages_0="disabled", pages_1_2="page_limit", pages_default=3,
                extra_picture="page_limit", invalid_pages=400, depth_9=400,
                fields_128="interaction_only", nodes_129=400, oversized=413,
                switched=sorted(SWITCH), concurrent_equal=2, recovery=True)


def scanlines(png):
    """Read the host encoder's unfiltered RGB rows. Never draw or change an image."""
    w, h = dimensions(png)
    assert png[24:29] == bytes([8, 2, 0, 0, 0])
    offset = 8
    chunks = []
    while offset < len(png):
        n = struct.unpack_from(">I", png, offset)[0]
        if png[offset + 4:offset + 8] == b"IDAT":
            chunks.append(png[offset + 8:offset + 8 + n])
        offset += n + 12
    stride = 1 + 3 * w
    data = zlib.decompressobj().decompress(b"".join(chunks), stride * h + 1)
    assert len(data) == stride * h
    edge = bytes([242, 246, 253]) * 12
    for y in range(h):
        start = y * stride
        assert data[start] == 0
        pixels = data[start + 1:start + stride]
        assert pixels.startswith(edge) and pixels.endswith(edge)
        if y < 6 or y > h - 7:
            assert pixels == edge * (w // 12)
        yield pixels


def bands(a, b):
    """One band per changed label, including row numbers spanning pages."""
    assert dimensions(a) == dimensions(b)
    ranges = []
    for y, (old, new) in enumerate(zip(scanlines(a), scanlines(b))):
        if old == new:
            continue
        if not ranges or y - ranges[-1][1] > 28:
            ranges.append([y, y])
        else:
            ranges[-1][1] = y
    return ranges


def verify_order(client, source, edit):
    """Give each item a distinct pattern of equal-width changes across runs.

    A missing, repeated, clipped-away or reordered label changes either the
    number of bands or which scanlines differ when probing a particular bit.
    """
    original = pages(client.post(source))
    assert original

    def locations(spec):
        changed = pages(client.post(spec))
        assert len(original) == len(changed)
        return [(i, lo, hi) for i, (a, b) in enumerate(zip(original, changed), 1)
                for lo, hi in bands(a, b)]

    all_changed = copy.deepcopy(source)
    markers = edit(all_changed, lambda _: True)
    coords = locations(all_changed)
    assert len(coords) == len(markers), (coords, markers)
    assert all(hi - lo >= 24 for _, lo, hi in coords)
    for bit in range(len(markers).bit_length()):
        def selected(i, mask=1 << bit):
            return bool((i + 1) & mask)
        changed = copy.deepcopy(source)
        edit(changed, selected)
        assert locations(changed) == [pos for i, pos in enumerate(coords) if selected(i)], bit
    return [{"marker": m, "page": i, "rows": [lo, hi]}
            for m, (i, lo, hi) in zip(markers, coords)]


def mark(n):
    # Equal-width edits preserve pagination. Each change must affect one band.
    if n["type"] == "Text":
        s = n["text"]
        if n["style"] == "code":
            n["text"] = s.replace("06", "89")
        else:
            i = 2 if s.startswith("**") else 0
            n["text"] = s[:i] + "景" + s[i + 1:]
        return s
    if n["type"] == "Plot":
        s = n["title"]
        n["title"] = "8" + s[1:]
        return s
    if n["type"] == "Metrics":
        n["items"][0]["value"] = "980 人"
        return "三项指标"
    if n["type"] == "Picture":
        n["alt"] = "西岸 · 清晨步道"
        return "图注"
    if n["type"] == "Table":
        n["rows"][0][0] = "东门"
        return "表格首行"
    return None


def verify_pixels(client):
    def edit_nodes(spec, select):
        markers = []
        for _, node in walk(spec["view"]["children"], True):
            if node["type"] in {"Question", "Group", "Rule"}:
                continue
            if select(len(markers)):
                markers.append(mark(node))
            else:
                markers.append(None)
        return markers

    def edit_rows(spec, select):
        rows = spec["view"]["children"][0]["rows"]
        for i, row in enumerate(rows):
            if select(i):
                row[1] = "80"
        return [r[0] for r in rows]

    evidence = verify_order(client, inputs("all"), edit_nodes)
    print("Ordered visible labels", len(evidence), flush=True)
    grid = dict(type="Table", columns=["编号", "数量"],
                rows=[[f"R{i:02}", "10"] for i in range(45)])
    before = tree(grid)
    rows = [r[0] for r in grid["rows"]]
    positions = verify_order(client, before, edit_rows)
    assert {p["page"] for p in positions} == {1, 2}
    text = client.post(before, 0)["text"]
    assert all(text.count(key) == 1 for key in rows)
    assert [text.index(key) for key in rows] == sorted(text.index(key) for key in rows)
    return dict(tree=evidence, table=positions)


def main():
    if not __debug__:
        raise RuntimeError("Run without Python optimization flags to enable assertions")
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("port", type=int)
    args.add_argument("--out", type=Path, default=DEFAULT)
    options = args.parse_args()
    dest = options.out
    dest.mkdir(parents=True, exist_ok=True)
    client = Client(options.port)
    data = samples(client, dest)
    data["limits"] = limits(client)
    data["pixel_checks"] = verify_pixels(client)
    (dest / "results.json").write_bytes(encoded(data))
    print("Passed:", dest)


if __name__ == "__main__":
    main()
