// Seven fixed synthetic inputs. No account, IM transport or arbitrary input.
import { readFileSync } from "node:fs";
const fixture = (name) =>
  JSON.parse(
    readFileSync("../../web/src/pages/ViewPreview/fixtures/" + name + ".json"),
  );
function stress(name) {
  const result = fixture("energy");
  const [table, line] = result.view.components;
  line.values = [-999999, 0, 999999];
  if (name === "duplicate") line.labels = ["中午", "中午", "傍晚"];
  table.rows = Array.from(
    { length: name === "long" ? 33 : name === "overflow" ? 90 : 0 },
    (_, i) =>
      name === "long"
        ? [
            String(i),
            "中文长表 · 早晨充电与公共照明，午间光照充足适合储能",
            String(i + 1),
          ]
        : [String(i), "储能".repeat(64), String(i)],
  );
  return result;
}
export const scenes = {
  month: fixture("month"),
  energy: fixture("energy"),
  review: fixture("review"),
  long: stress("long"),
  empty: stress("empty"),
  duplicate: stress("duplicate"),
  overflow: stress("overflow"),
};

const [metrics, trend, table] = scenes.month.view.components;
function single(title, body, ...components) {
  return {
    version: 1,
    view: { type: "Report", summary: { title, body }, components },
  };
}
export const singles = {
  Card: single("今日简报", "阅读与家务记录更新于周五。"),
  CardHeader: single("周末骑行计划", "集合时间 · 上午九点"),
  TextContent: single("值班记录", "今天测试了三块太阳能板，所有读数均已复核。"),
  EntityList: single("积分概览", "本月积分收支", metrics),
  Table: single("项目明细", "按项目列出积分变化", table),
  LineChart: single(trend.title, "五个时段 · 单位为分", trend),
  negative: single(
    "光伏净电量",
    "负值表示从电网取电。",
    scenes.energy.view.components[1],
  ),
};
export async function snapshots(port, inputs = { ...scenes, ...singles }) {
  if (!/^[1-9]\d{3,4}$/.test(port))
    throw Error("Pass isolated loopback preview port");
  const url = "http://127.0.0.1:" + port + "/_bifrost/api";
  const headers = {
    "Content-Type": "application/json",
    "X-Client-Id": "openui-offline-gallery",
  };
  async function request(path, data) {
    const res = await fetch(url + path, {
      headers,
      method: data ? "POST" : "GET",
      body: JSON.stringify(data),
      redirect: "error",
    });
    if (!res.ok) throw Error(path + " " + res.status);
    return res.json();
  }
  headers["X-Bifrost-CSRF"] = (await request("/security/csrf")).csrf_token;
  const result = {};
  for (const [name, input] of Object.entries(inputs)) {
    const { feishu, feishu_warnings, images, text, web, reply, display } =
      await request("/im-gateway/view-preview", input);
    if ((feishu && feishu.schema !== "2.0") || !Array.isArray(images))
      throw Error("Invalid snapshot " + name);
    if (!web.tree && name !== "overflow" && !images.length)
      throw Error("No PNG: " + name);
    result[name] = {
      input,
      feishu,
      feishu_warnings,
      images,
      text,
      web,
      reply,
      display,
    };
  }
  return result;
}
