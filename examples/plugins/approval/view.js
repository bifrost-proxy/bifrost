function Quick({ data, sdk, locale, actions }) {
  const h = React.createElement;
  const zh = locale.startsWith("zh");
  const [message, setMessage] = React.useState("");
  return h(
    "main",
    null,
    h("p", null, (zh ? "余额 " : "Balance ") + data.balance),
    actions.includes("debit") &&
      h(
        "button",
        {
          onClick: async () => {
            try {
              await sdk.run("debit", { units: 2 });
              setMessage(zh ? "请查看业务审批" : "Check approvals");
            } catch {
              setMessage(zh ? "未提交" : "Not submitted");
            }
          },
        },
        zh ? "兑换 2 积分" : "Redeem 2 points",
      ),
    h("p", null, message),
  );
}
Bifrost.mount(Quick);
