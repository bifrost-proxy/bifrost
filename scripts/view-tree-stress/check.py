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
    for name, count, limit in [("single", 1, 1), ("all", 3, None), ("nested", 1, None)]:
        spec = inputs(name)
        result = client.post(spec, limit)
        data[name] = export(dest, name, spec, result, count)
        normalized = {"version": 1, "view": {"type": "Tree", **result["web"]["tree"]}}
        assert client.post(normalized, limit) == result
        print(name, data[name], flush=True)
    return data


def collect(client, spec, limit=3):
    first = 1
    result = None
    while first:
        r = client.request(ENDPOINT + f"?pages={limit}&from_page={first}", encoded(spec))
        assert r["first_page"] == first and 0 < len(r["images"]) <= limit
        assert sum(map(len, pages(r))) <= 12 * 1024**2
        if result is None:
            result = dict(r, images=[])
        for k in ("total_pages", "text", "reply", "web"):
            assert r[k] == result[k]
        result["images"].extend(r["images"])
        first = r["next_page"]
        if first:
            assert first == len(result["images"]) + 1 and first <= r["total_pages"]
            assert r["image_status"] == "partial" and r["page_message"]
        else:
            assert r["image_status"] == "rendered"
    assert len(result["images"]) == result["total_pages"]
    return result


def long_table():
    spec = tree(dict(type="Text", style="heading", text="各站点记录"),
                dict(type="Table", columns=["序号", "站点", "数量"],
                     rows=[[f"R{i:03}", "南岸观测点", str(i + 10)] for i in range(120)]))
    spec["view"]["title"] = "周日 · 观测日志"
    return spec


def wide_table():
    spec = tree(dict(type="Table", columns=["站点", "天气记录", "工作记录", "观察记录", "备注说明", "复核记录"],
                     rows=[[f"R{i:02}"] + [(str(i + 1) + "号" + x + "东部森林观测站沿湖步道叶片采样区。" * 16)[:256]
                                           for x in "甲乙丙丁戊"] for i in range(3)]))
    spec["view"]["title"] = "极宽表 · 三行六列"
    return spec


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
    disabled = client.post(spec, 0)
    assert not disabled["images"] and disabled["image_status"] == "disabled"
    assert disabled["text"] == expected["text"]
    for size in (1, 2):
        assert collect(client, spec, size)["images"] == expected["images"]
    extra = copy.deepcopy(spec)
    extra["view"]["children"].append(dict(type="Picture", asset="lake", alt="额外图片"))
    assert all(label in expected["reply"] for label in
               ("来园方式", "公交站点", "最喜欢的活动", "活动安排", "体验评分", "评分说明"))
    assert "想看哪一项" not in expected["reply"] and "每名观察员" not in expected["reply"]
    extra2 = copy.deepcopy(extra)
    extra2["view"]["children"].append(dict(type="Picture", asset="sunset", alt="最后一幅"))
    counts = {}
    for name, case in [("extra", extra), ("extra2", extra2), ("long", long_table()), ("wide", wide_table())]:
        joined = collect(client, case)
        counts[name] = joined["total_pages"]
        assert counts[name] == {"extra": 3, "extra2": 4, "long": 4, "wide": 7}[name], counts
        if name == "extra2":
            # Both trailing pictures belong on the final page, in source order.
            original = pages(joined)
            edits = []
            for pos in (-2, -1):
                changed = copy.deepcopy(case)
                changed["view"]["children"][pos]["asset"] = "dawn"
                compared = pages(collect(client, changed))
                assert original[:-1] == compared[:-1] and len(compared) == 4
                marks = bands(original[-1], compared[-1])
                assert marks
                edits.append((marks[0][0], marks[-1][-1]))
            assert edits[0][1] < edits[1][0]
        assert collect(client, case, 1)["images"] == joined["images"]
        assert joined["text"] == client.post(case, 0)["text"]
        if name == "extra":
            assert "额外图片" in joined["text"] and joined["reply"] == expected["reply"]
        print(name, counts[name], "pages", flush=True)
    for query in ("?from_page=0", "?from_page=4", "?from_page=129", "?pages=2&pages=3"):
        client.request(ENDPOINT + query, encoded(spec), 400)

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
    return dict(pages_0="disabled", pages_1_2="partial", pages_default=3,
                resumed=counts, invalid_pages=400, depth_9=400,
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
    original = pages(collect(client, source))
    assert original

    def locations(spec):
        changed = pages(collect(client, spec))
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
        rows = spec["view"]["children"][-1]["rows"]
        for i, row in enumerate(rows):
            if select(i):
                row[1] = "东岸观测点"
        return [r[0] for r in rows]

    evidence = verify_order(client, inputs("all"), edit_nodes)
    print("Ordered visible labels", len(evidence), flush=True)
    before = long_table()
    rows = [r[0] for r in before["view"]["children"][-1]["rows"]]
    positions = verify_order(client, before, edit_rows)
    assert {p["page"] for p in positions} == {1, 2, 3, 4}
    headers = copy.deepcopy(before)
    headers["view"]["children"][-1]["columns"][0] = "编号"
    header_pages = pages(collect(client, headers))
    original = pages(collect(client, before))
    assert len(header_pages) == len(original) == 4
    for i, (a, b) in enumerate(zip(original, header_pages), 1):
        header = bands(a, b)
        first = next(p for p in positions if p["page"] == i)
        assert len(header) == 1 and header[0][1] < first["rows"][0]

    # Probe a distinct, equal-width edit at both ends of every long cell.
    wide = wide_table()
    wide_images = pages(collect(client, wide))
    for col in range(1, 6):
        edited = copy.deepcopy(wide)
        for row in edited["view"]["children"][0]["rows"]:
            row[col] = row[col][0] + "段" + row[col][2:-1] + "终"
        changed = pages(collect(client, edited))
        assert len(changed) == len(wide_images)
        hits = [(i, a, b) for i, pair in enumerate(zip(wide_images, changed), 1)
                if pair[0] != pair[1] for a, b in bands(*pair)]
        assert len(hits) == 6, (col, hits)
        print("Wide column", col, "first/last lines", hits, flush=True)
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
