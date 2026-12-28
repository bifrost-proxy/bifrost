import type { PrivateService, PrivateNetworkSnapshot } from "../../api/policy";

export function allowedSources(
  policy: Pick<PrivateNetworkSnapshot, "effective" | "rules" | "groups">,
  target: string,
  { transport, port }: PrivateService,
) {
  const ids = new Set<string>();
  if (policy.effective) {
    for (const rule of policy.rules)
      if (rule.to === target && rule[transport].includes(port))
        ids.add(rule.from);
    for (const group of policy.groups)
      if (
        group.mutual &&
        group.members.includes(target) &&
        group[transport].includes(port)
      )
        group.members.forEach((id) => ids.add(id));
  }
  ids.delete(target);
  return [...ids];
}

export function parseServices(raw: string): PrivateService[] | undefined {
  if (!raw.trim()) return [];
  const seen = new Set<string>();
  const specs: PrivateService[] = [];
  for (const entry of raw.trim().split(/[\s,]+/)) {
    const match =
      /^([a-z](?:[a-z0-9-]{0,30}[a-z0-9])?):(tcp|udp):([1-9]\d{0,4})$/.exec(
        entry,
      );
    if (!match || +match[3] > 65535 || specs.length >= 8) return;
    const [, service, transport, port] = match;
    const key = service + ":" + transport;
    if (seen.has(key)) return;
    seen.add(key);
    specs.push({ service, transport: transport as "tcp" | "udp", port: +port });
  }
  return specs;
}
