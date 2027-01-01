function Cards({ data, actions, locale, sdk }) {
  const h = React.createElement;
  const zh = locale.startsWith("zh");
  const [busy, setBusy] = React.useState(false);
  const [status, setStatus] = React.useState("");
  async function request() {
    setBusy(true);
    setStatus("");
    try {
      await sdk.run("debit", { units: 2, note: "Story time" });
      setStatus(
        zh ? "请在业务审批中查看申请进度" : "Check the request in Approvals",
      );
    } catch {
      setStatus(
        zh
          ? "未提交，请检查授权或余额"
          : "Not submitted. Check access and balance.",
      );
    } finally {
      setBusy(false);
    }
  }
  return h(
    "main",
    null,
    h(
      "section",
      {
        style: {
          background: "var(--panel)",
          borderRadius: 16,
          padding: 16,
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 12,
          flexWrap: "wrap",
        },
      },
      h(
        "div",
        null,
        zh ? "我的积分" : "My points",
        h("h1", { style: { margin: 0 } }, data.mine),
      ),
      actions.includes("debit") &&
        h(
          "button",
          {
            disabled: busy || data.mine < 2,
            onClick: request,
            style: {
              background: "#166557",
              color: "white",
              opacity: busy || data.mine < 2 ? 0.55 : 1,
            },
          },
          zh ? "申请兑换 2 分" : "Request 2 points",
        ),
    ),
    h("p", { role: "status" }, status),
    h("strong", null, zh ? "最近流水" : "Latest entries"),
    data.rows.length
      ? data.rows.map((row, i) =>
          h(
            "div",
            {
              key: i,
              style: {
                display: "flex",
                justifyContent: "space-between",
                gap: 10,
                borderBottom: "1px solid var(--panel)",
                padding: "12px 0",
              },
            },
            h(
              "div",
              null,
              row.note,
              h(
                "small",
                { style: { display: "block", opacity: 0.7 } },
                row.account,
              ),
            ),
            h("strong", null, (row.delta > 0 ? "+" : "") + row.delta),
          ),
        )
      : h("p", null, zh ? "暂无记录" : "No entries yet"),
  );
}
Bifrost.mount(Cards);
