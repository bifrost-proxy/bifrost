({
  mine(_, host) {
    return { text: host.get().notes[host.context.member] ?? "" };
  },
  save({ text }, host) {
    if (text.length > 256) throw Error("Note too long");
    const { notes } = host.get();
    notes[host.context.member] = text;
    host.set({ notes });
    return { saved: true };
  },
})
