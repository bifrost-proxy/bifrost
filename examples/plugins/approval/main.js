(() => {
  const balance = (host) =>
    100 +
    (host.db.aggregate("ledger", {
      op: "sum",
      field: "delta",
      where: { member: host.context.member },
    }) || 0);
  return {
    summary(_, host) {
      return { balance: balance(host) };
    },
    debit({ units }, host) {
      const { member, approval } = host.context;
      if (!approval || approval.undo || units <= 0 || units > balance(host))
        throw Error("Invalid redemption");
      host.db.insert("ledger", approval.id, { member, delta: -units });
      return { balance: balance(host) };
    },
    refund({ units }, host) {
      const { id, member, undo } = host.context.approval;
      const original = host.db.get("ledger", id);
      if (!undo || original.member !== member || original.delta !== -units)
        throw Error("Invalid redemption");
      host.db.insert("ledger", "refund-" + id, { member, delta: units });
      return { returned: units };
    },
  };
})()
