(() => {
  function balance(db, where = {}) {
    return db.aggregate("ledger", { op: "sum", field: "delta", where }) ?? 0;
  }

  function post(host, { member, units, note, private: memo = "" }, kind) {
    if (!/^[a-f0-9]{64}$/.test(member) || units < 1 || units > 100 ||
        !note.trim() || note.length > 64 || memo.length > 64)
      throw Error("Check the member ID, points (1–100) and note");
    if (kind === "refund") {
      const original = host.db.get("ledger", "debit-" + host.context.approval.id);
      if (original?.member !== member || original.delta !== -units)
        throw Error("Original debit mismatch");
    }
    const delta = kind === "debit" ? -units : units;
    if (balance(host.db, { member }) + delta < 0)
      throw Error("Insufficient points");
    // The approval ID is stable across preview and execution. A refund gets its own row.
    const id = kind === "award" ? host.revision : host.context.approval.id;
    host.db.insert("ledger", kind + "-" + id, {
      ...(kind === "debit" ? {} : { member }), delta, note: note.trim(), private: memo || kind,
    });
    return { balance: balance(host.db, { member }) };
  }

  return {
    report(_, host) {
      const where = { member: host.context.member };
      const latest = host.db.query("ledger", { where, descending: true, limit: 12 }).rows;
      const entries = latest.map(row => row.data);
      // Notes stay unmodified in the ledger. Escape reserved display characters
      // at the plain-text projection boundary.
      const note = s => s.replace(/[\x00-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/g, " ")
        .replace(/</g, "＜").replace(/>/g, "＞").replace(/\//g, "／")
        .replace(/{/g, "｛").replace(/}/g, "｝").replace(/javascript:/gi, "javascript：").trim();
      const children = [
        {type:"Text",style:"body",text:"仅统计本人流水。兑换需他人审批，批准后由本人确认执行。"},
        {type:"Metrics",items:[
          {label:"可用积分",value:String(balance(host.db,where))},
          {label:"累计笔数",value:String(host.db.aggregate("ledger",{where}))}
        ]}
      ];
      const points = entries.map(row=>row.delta).reverse();
      if (points.length >= 2) children.push({
        type:"Plot",kind:"line",title:"最近积分变动 · 由早到晚",
        labels:points.map((_,i)=>String(i+1)),
        series:[{name:"分",values:points}]
      });
      children.push({type:"Table",columns:["最近流水 · 新到旧","变动"],rows:entries.map(row=>[
        note(row.note) || "积分变动", (row.delta>0?"+":"")+row.delta
      ])});
      return {tree:{title:"我的积分账本",children}};
    },
    summary(_, host) {
      // The host applies the same row policy to sums, counts and queries.
      const latest = host.db.query("ledger", { descending: true, limit: 30 });
      return {
        balance: balance(host.db),
        mine: balance(host.db, {member: host.context.member}),
        total: host.db.aggregate("ledger", {}),
        reminders: host.get().reminders,
        rows: latest.rows.map(({ data }) => ({
          ...data, account: data.member.slice(0, 8),
        })),
      };
    },
    award(input, host) { return post(host, input, "award"); },
    debit(input, host) { return post(host, {...input, member: host.context.member}, "debit"); },
    refund(input, host) { return post(host, {...input, member: host.context.approval.member}, "refund"); },
    reminder({ at }, host) {
      host.jobs.enqueue("reminder", { at, payload: {} });
      return { queued: true };
    },
    receive({ event }, host) {
      if (host.event?.topic !== "family.reminder" || host.event.id !== event.id)
        throw Error("Expected an internal reminder");
      const reminders = host.get().reminders + 1;
      host.set({ reminders });
      return { reminders };
    },
  };
})()
