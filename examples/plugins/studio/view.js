function Gallery({ data, sdk, locale, actions }) {
  const h = React.createElement;
  const [pending, setPending] = React.useState(false);
  const [error, setError] = React.useState("");
  const zh = locale.startsWith("zh");
  const colors = [
    ["Lagoon", "#007D83"],
    ["Iris", "#7165CD"],
    ["Apricot", "#F09958"],
  ];
  const invoke = async (action, input) => {
    setPending(true);
    setError("");
    try {
      await sdk.run(action, input);
    } catch {
      setError(zh ? "写入失败，请重试" : "Could not save. Try again.");
    } finally {
      setPending(false);
    }
  };
  return h(
    "main",
    null,
    h("h2", null, (zh ? "色样集" : "Swatches") + " · " + data.total),
    h(
      "div",
      {
        style: {
          display: "flex",
          gap: 4,
          overflow: "hidden",
          borderRadius: 12,
          minHeight: 118,
          background: "var(--panel)",
        },
      },
      ...data.swatches.map(({ name, color }, i) =>
        h("div", {
          key: i,
          title: name,
          style: { flex: 1, background: color, minHeight: 118 },
        }),
      ),
    ),
    h(
      "p",
      null,
      data.names.join(" · ") ||
        (zh ? "选择颜色创建第一个色样" : "Pick your first color"),
    ),
    actions.includes("paint") &&
      colors.map(([name, color]) =>
        h(
          "button",
          {
            key: name,
            disabled: pending,
            onClick: () => invoke("paint", { name, color }),
            style: { borderBottom: "4px solid " + color },
          },
          "+ " + name,
        ),
      ),
    h("p", null, (zh ? "可用色点" : "Credits") + " · " + data.balance),
    actions.includes("redeem") &&
      h(
        "button",
        {
          disabled: pending || data.balance < 1,
          onClick: () => invoke("redeem", { units: 1 }),
        },
        zh ? "兑换 1 色点" : "Redeem 1 credit",
      ),
    h("p", { role: "alert" }, error),
  );
}
Bifrost.mount(Gallery);
