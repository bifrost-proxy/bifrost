({
  submit({ capability, params }, host) {
    return { index: host.jobs.enqueue(capability, params) };
  },
  receive({ event }, host) {
    if (host.event?.id !== event.id || !host.event)
      throw Error("Expected a host event");
    const received = host.get().received + 1;
    host.set({ last: event, received });
    return { received };
  },
  latest(_, host) {
    return host.get();
  },
})
