({
  summary(_, host) {
    // The same query works for a member and a manager. The host enforces
    // record visibility before applying pagination, projection and totals.
    const db = host.db;
    const page = db.query("ledger", { descending: true, limit: 20 });
    return {
      member: host.context.member,
      balance: db.aggregate("ledger", { op: "sum", field: "delta" }) ?? 0,
      count: db.aggregate("ledger"),
      rows: page.rows.map(({ id, data }) => ({ id, ...data })),
    };
  },
  award(input, host) {
    if (input.delta < 1 || input.delta > 100 || input.note.length > 80) {
      throw Error("Invalid award");
    }
    const id = "entry-" + host.revision;
    host.db.insert("ledger", id, input);
    return { id };
  },
  annotate({ id, note }, host) {
    if (note.length > 80) throw Error("Note too long");
    host.db.update("ledger", id, { note });
    return { entry: host.db.get("ledger", id) };
  },
})
