(() => {
  const balance = db => db.aggregate("ledger", { op: "sum", field: "units" }) || 0;
  return {
    palette(_, host) {
      // Older installations keep their snapshot. New swatches live in the ledger.
      const { swatches } = host.get();
      const mix = new Map();
      const where = { kind: "paint" };
      const latest = host.db.query("ledger", { where, limit: 50, descending: true });
      const samples = swatches.concat(latest.rows.reverse().map(({ data }) => ({
        name: data.name, color: data.color
      }))).slice(-50);
      for (const { color } of samples) mix.set(color, (mix.get(color) || 0) + 1);
      return {
        total: swatches.length + host.db.aggregate("ledger", { where }),
        balance: balance(host.db),
        swatches: samples,
        names: samples.map(s => s.name),
        series: Array.from(mix, ([label, value]) => ({ label, value })),
      };
    },
    announce(input, host) {
      host.events.emit("swatch.added", input);
      return { queued: true };
    },
    onSwatch({ event }, host) {
      if (host.event?.topic !== "swatch.added" || host.event.id !== event.id)
        throw Error("Expected a swatch event");
      return this.paint(event.payload, host);
    },
    paint({ name, color }, host) {
      if (!name.trim() || name.length > 40 || !/^#[0-9a-f]{6}$/i.test(color))
        throw Error("Invalid swatch");
      host.db.insert("ledger", "paint-" + host.revision, {
        kind: "paint", name: name.trim(), color: color.toUpperCase(), units: 1,
      });
      return { total: host.get().swatches.length +
        host.db.aggregate("ledger", { where: { kind: "paint" } }) };
    },
    supply({ count, note }, host) {
      if (count < 1 || count > 48 || note.length > 1024) throw Error("Invalid supply");
      host.db.batch(Array.from({ length: count }, (_, i) => ({
        op: "insert", collection: "ledger", id: "s-" + host.revision + "-" + i,
        data: { kind: "supply", name: note, color: "", units: 1 },
      })));
      return { balance: balance(host.db) };
    },
    redeem({ units }, host) {
      if (units <= 0 || balance(host.db) < units) throw Error("Insufficient credits");
      host.db.insert("ledger", "redeem-" + host.revision, {
        kind: "redeem", name: "", color: "", units: -units,
      });
      return { balance: balance(host.db) };
    },
    history({ after, limit }, host) {
      const page = host.db.query("ledger", { after, limit });
      return { rows: page.rows, next: page.next || 0 };
    },
  };
})()
