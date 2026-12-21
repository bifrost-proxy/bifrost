import test from "node:test";
import assert from "node:assert/strict";

import config from "../.vitepress/config.mjs";

test("docs logo uses a native same-tab navigation to the static home page", () => {
  assert.deepEqual(config.themeConfig.logoLink, {
    link: config.base,
    target: "_self",
  });
});

test("each documentation locale keeps its own navigation and headings", () => {
  const zh = config.themeConfig;
  const en = config.locales.en.themeConfig;
  assert.equal(zh.outline.label, "本页内容");
  assert.equal(en.outline.label, "On this page");
  assert.equal(zh.nav.find((item) => item.text === "安装").link, "/getting-started/installation");
  assert.equal(en.nav.find((item) => item.text === "Installation").link, "/en/getting-started/installation");
  assert.equal(config.locales.root.link, "/docs/");
  assert.equal(config.locales.en.link, "/en/getting-started/overview");
});

test("Chinese and English sidebars stay structurally symmetric", () => {
  const zhSidebar = config.themeConfig.sidebar["/docs/"];
  const enSidebar = config.themeConfig.sidebar["/en/reference/"];

  assert.equal(zhSidebar.length, enSidebar.length);
  assert.equal(zhSidebar.length, 4);

  for (let index = 0; index < zhSidebar.length; index += 1) {
    const zhLinks = zhSidebar[index].items.map((item) => item.link);
    const enLinks = enSidebar[index].items.map((item) => item.link.replace(/^\/en/, ""));
    assert.deepEqual(enLinks, zhLinks);
  }
});
