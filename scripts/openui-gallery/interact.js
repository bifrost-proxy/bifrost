// Run on a freshly loaded gallery in a Bifrost test tab.
(async () => {
  const sleep = (ms = 100) => new Promise((r) => setTimeout(r, ms));
  const q = (s, i = 0) => document.querySelectorAll(s)[i];
  const web = (s) => q("#official " + s);
  const actions = {};
  const current = () => q("#events")?.innerText ?? "";
  async function show(id) {
    const el = q('select[aria-label="样例"]');
    el.value = id;
    el.dispatchEvent(new Event("change", { bubbles: true }));
    await sleep();
  }
  async function click(selector, i = 0) {
    const e = q(selector, i);
    if (!e) throw Error(selector + i);
    e.click();
    await sleep();
  }
  async function type(t, value) {
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(t), "value").set.call(
      t,
      value,
    );
    t.dispatchEvent(new Event("input", { bubbles: true }));
    await sleep();
  }
  const key = (e, name) =>
    e.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: name,
        bubbles: true,
        cancelable: true,
      }),
    );
  async function check(id, perform) {
    await show(id);
    try {
      actions[id] = await perform();
    } catch (e) {
      actions[id] = String(e);
    }
  }
  await check("Form", async () => {
    const submit = () => click("#official button", 1);
    await submit();
    const required =
      !current() && q("#official").innerText.includes("required");
    await type(web("input"), "阅");
    await submit();
    const min = !current().includes("continue_conversation");
    await type(web("input"), "阅读");
    await submit();
    return {
      required,
      min,
      sentToLocalHandler:
        current().includes("continue_conversation") &&
        current().includes("阅读"),
    };
  });
  for (const [id, selector, i] of [
    ["SwitchGroup", "[role=switch]", 1],
    ["CheckBoxGroup", "[role=checkbox]", 1],
    ["RadioGroup", "[role=radio]", 1],
    ["Chips", "[role=option]", 1],
    ["OptionCards", "[role=radio]", 1],
    ["Buttons", "button", 0],
    ["IconButton", "button", 0],
    ["FollowUpBlock", "button", 1],
  ].filter(([id]) => [...q("select").options].some((o) => o.value === id)))
    await check(id, async () => {
      await click("#official " + selector, i);
      const result = current();
      if (["Chips", "OptionCards"].includes(id)) {
        const last = q("#official " + selector, 2);
        last.click();
        await sleep();
        if (!last.disabled || current() !== result)
          throw Error("disabled item changed");
      }
      return result;
    });
  await check("Slider", async () => {
    key(web("[role=slider]"), "ArrowRight");
    await sleep();
    return current();
  });
  await check("TextArea", async () => {
    await type(web("textarea"), "本地记录");
    return current();
  });
  await check("Select", async () => {
    key(web("[role=combobox]"), "ArrowDown");
    await sleep();
    key(q("[role=option]", 1), "Enter");
    await sleep();
    return current();
  });
  for (const id of ["DatePicker", "range"])
    await check(id, async () => {
      await click(".openui-date-picker-renderer-floating-input-container");
      const day = (n) =>
        [...document.querySelectorAll("button")].find((e) => e.innerText === n);
      day("12").click();
      await sleep();
      if (id === "range") {
        day("15").click();
        await sleep();
      }
      return current();
    });
  await check("Tabs", async () => {
    q("#official [role=tab]", 1).dispatchEvent(
      new MouseEvent("mousedown", { button: 0, bubbles: true }),
    );
    await sleep();
    return q("#official").innerText;
  });
  for (const id of ["Accordion", "SectionBlock"].filter((id) =>
    [...q("select").options].some((o) => o.value === id),
  ))
    await check(id, async () => {
      const btn = web(
        id === "Accordion"
          ? ".openui-accordion-trigger"
          : ".openui-foldable-section-trigger",
      );
      const before = btn.ariaExpanded;
      btn.click();
      await sleep(320);
      return before !== btn.ariaExpanded;
    });
  await check("Carousel", async () => {
    await click("#official button");
    await sleep(450);
    return [...document.querySelectorAll("#official *")].some(
      (e) => e.scrollLeft > 0,
    );
  });
  await check("ImageGallery", async () => {
    await click("#official img");
    return !!q("[role=dialog]") || document.images.length > 3;
  });
  await check("EditableTable", async () => {
    const cell = web("td div");
    cell.click();
    await sleep();
    cell.click();
    await sleep();
    const t = web("input") || web("textarea");
    await type(t, "阅读计划");
    key(t, "Enter");
    t.blur();
    await sleep();
    const changed = q("#official").innerText.includes("阅读计划");
    const save = [...document.querySelectorAll("#official button")].find((e) =>
      e.innerText.includes("Save Changes"),
    );
    save.click();
    await sleep();
    return changed && current().includes("阅读计划");
  });
  if ([...q("select").options].some((o) => o.value === "Modal"))
    await check("Modal", async () => {
      const dialog = q("[role=dialog]");
      key(dialog, "Escape");
      await sleep(450);
      return !q("[role=dialog]");
    });
  return actions;
})();
