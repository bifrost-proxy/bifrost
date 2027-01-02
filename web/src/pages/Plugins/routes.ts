import type { Instance } from "./model";

export function appPath(item: Pick<Instance, "plugin" | "id">, view?: string) {
  return (
    "/apps/" +
    [item.plugin, item.id, ...(view ? [view] : [])]
      .map(encodeURIComponent)
      .join("/")
  );
}

// The catalog has already been filtered by the host. Never substitute a
// different instance for an explicit deep link, even after revocation.
export function selectApp(
  instances: Instance[],
  plugin: string,
  instance?: string,
) {
  const options = instances.filter((i) => i.plugin === plugin && i.enabled);
  const item =
    instance === undefined
      ? options.length === 1
        ? options[0]
        : undefined
      : options.find((i) => i.id === instance);
  return {
    options,
    item,
    unavailable: !item && (instance !== undefined || !options.length),
  };
}
