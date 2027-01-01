import type { Fields } from "./model";

export interface Review extends Fields {
  instance: string;
  capability: { id: string; kind: string; resource: string; action: string };
  delegate_seconds?: number | null;
  confirm?: string;
  generation?: string;
  id?: string;
  status?: string;
}

// Construct a fresh owner request. Never spread untrusted job input or result.
export function approval(instance: string, generation: string, detail: Review) {
  if (detail.instance !== instance || !detail.confirm) return;
  const base = { op: "jobs", instance, confirm: detail.confirm };
  if (detail.id && detail.status === "pending")
    return { ...base, command: "approve", job: detail.id };
  if (!detail.id && generation === detail.generation)
    return {
      ...base,
      command: "grant",
      capability: detail.capability.id,
      ...(detail.delegate_seconds == null
        ? {}
        : { delegate_seconds: detail.delegate_seconds }),
    };
}
