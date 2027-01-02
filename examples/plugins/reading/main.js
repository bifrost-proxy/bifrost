({
  summary(_, { db }) {
    const total =
      db.aggregate("sessions", { op: "sum", field: "minutes" }) ?? 0;
    const rows = db
      .query("sessions", { descending: true, limit: 20 })
      .rows.map(({ data }) => [data.book, String(data.minutes)]);
    return {
      tree: {
        title: "阅读记录",
        children: [
          {
            type: "Metrics",
            items: [{ label: "累计分钟", value: String(total) }],
          },
          { type: "Table", columns: ["最近阅读", "分钟"], rows },
        ],
      },
    };
  },
  record({ book, minutes }, host) {
    book = book.trim();
    if (
      !book ||
      book.length > 64 ||
      /[<>\x00-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]|\/\/|javascript:|\$\{|\{\{/i.test(
        book,
      ) ||
      minutes < 1 ||
      minutes > 1440
    )
      throw Error("Invalid reading session");
    host.db.insert("sessions", "log-" + host.revision, { book, minutes });
    return { saved: true };
  },
})
