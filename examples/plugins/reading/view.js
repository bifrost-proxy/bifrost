function Journal({ data, actions, sdk, locale }) {
  const h = React.createElement;
  const zh = locale === "zh-CN";
  const [book, title] = React.useState("");
  const [minutes, duration] = React.useState("15");
  const [busy, pending] = React.useState(false);
  const [error, fail] = React.useState("");
  const [total, table] = data.tree.children;
  const field = {
    background: "transparent",
    color: "inherit",
    font: "inherit",
    border: "1px solid",
    borderRadius: 6,
    padding: 8,
    minWidth: 0,
  };
  async function submit(e) {
    e.preventDefault();
    if (busy) return;
    pending(true);
    try {
      await sdk.run("record", { book, minutes: Number(minutes) });
      title("");
      fail("");
    } catch {
      fail(
        zh ? "请检查书名、时长和权限" : "Check the title, duration and access",
      );
    } finally {
      pending(false);
    }
  }
  return h(
    "main",
    { style: { padding: 12, maxWidth: 540, margin: "auto" } },
    h("h2", null, zh ? "我的阅读手记" : "My reading journal"),
    h(
      "p",
      null,
      h("strong", { style: { fontSize: 32 } }, total.items[0].value),
      zh ? " 分钟" : " minutes",
    ),
    actions.includes("record") &&
      h(
        "div",
        { style: { display: "grid", gap: 10 } },
        h("input", {
          "aria-label": "Book",
          placeholder: zh ? "书名" : "Book",
          style: field,
          required: true,
          maxLength: 64,
          value: book,
          onChange: (e) => title(e.target.value),
        }),
        h(
          "label",
          null,
          zh ? "分钟 " : "Minutes ",
          h("input", {
            type: "number",
            min: 1,
            max: 1440,
            required: true,
            style: field,
            value: minutes,
            onChange: (e) => duration(e.target.value),
          }),
        ),
        h(
          "button",
          {
            type: "button",
            onClick: submit,
            style: field,
            disabled:
              busy ||
              !book.trim() ||
              !Number.isInteger(Number(minutes)) ||
              Number(minutes) < 1 ||
              Number(minutes) > 1440,
          },
          zh ? "记录阅读" : "Log reading",
        ),
        error && h("span", { role: "alert" }, error),
      ),
    h("h3", null, zh ? "最近 20 次" : "Last 20 sessions"),
    table.rows.length
      ? table.rows.map(([name, n], i) =>
          h(
            "p",
            { key: i, style: { overflowWrap: "anywhere" } },
            name,
            " · ",
            n,
            " min",
          ),
        )
      : h("p", null, zh ? "还没有记录" : "No sessions yet"),
  );
}
Bifrost.mount(Journal);
