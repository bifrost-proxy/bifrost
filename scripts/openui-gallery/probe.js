// Run as one expression in Bifrost browser eval on the isolated gallery.
(async () => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const q = (s) => document.querySelector(s);
  const el = q('select[aria-label="样例"]');
  const results = [];
  for (const { value: id } of [...el.options]) {
    el.value = id;
    el.dispatchEvent(new Event("change", { bubbles: true }));
    await sleep(140);
    const root = q("#official");
    const dialog = q("[role=dialog]");
    const json = q(".pane:nth-child(2) pre");
    const feishu = json ? JSON.parse(json.textContent) : null;
    const pngs = [...document.querySelectorAll(".pane:nth-child(3) img")];
    await Promise.all(pngs.map((i) => i.decode()));
    results.push({
      reply: q(".pane:nth-child(3)").textContent.slice(0, 80),
      cardVersion: feishu?.schema ?? null,
      tags: feishu?.body.elements.map((e) => e.tag) ?? [],
      pngs: pngs.map((i) => i.naturalWidth),
      id,
      height: root.offsetHeight,
      text: (dialog || root).innerText.slice(0, 60),
      graphics: root.querySelectorAll("svg path, svg rect, svg circle, canvas")
        .length,
      images: [...root.querySelectorAll("img")].map((i) => i.naturalWidth),
      controls: root.querySelectorAll(
        "button,input,textarea,[role=switch],[role=slider]",
      ).length,
      overflow: document.documentElement.scrollWidth - innerWidth,
      errors: [...document.querySelectorAll("[role=alert]")].map((e) =>
        e.innerText.slice(0, 160),
      ),
      dialog: !!dialog,
    });
  }
  return results;
})();
