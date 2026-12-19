import { get, post } from "./client";
export const collections = [
  "nodes",
  "sets",
  "groups",
  "routes",
  "bindings",
] as const;
export type Collection = (typeof collections)[number];
export type Entity = Record<string, string | string[] | null>;
export type Policy = Record<Collection, Entity[]>;
export interface Snapshot {
  revision: number;
  document: Policy;
  history: [number, Policy][];
}
export const loadPolicy = () => get<Snapshot>("/policy");
export const publish = (revision: number, document: Policy) =>
  post<Snapshot>("/policy", { action: "publish", revision, document });
export const rollback = (revision: number, to: number) =>
  post<Snapshot>("/policy", { action: "rollback", revision, to });
export const validate = (document: Policy) =>
  post("/policy", { action: "validate", document });
export const explain = (protocol: string, user: string, host: string) =>
  post<{ target: string; matched?: string }>("/policy", {
    action: "explain",
    protocol,
    user,
    host,
  });
export function parseDraft(text: string): Policy {
  const doc = JSON.parse(text);
  if (
    !doc ||
    !collections.every(
      (k) =>
        Array.isArray(doc[k]) &&
        doc[k].every(
          (item: unknown) =>
            !!item &&
            typeof item === "object" &&
            !Array.isArray(item) &&
            Object.values(item).every(
              (v) =>
                v === null ||
                typeof v === "string" ||
                (Array.isArray(v) && v.every((s) => typeof s === "string")),
            ),
        ),
    )
  )
    throw Error("Expected nodes, sets, groups, routes and bindings arrays");
  return doc;
}
export function move(rows: Entity[], index: number, offset: number) {
  const next = rows.slice();
  const dest = index + offset;
  if (index >= 0 && index < rows.length && dest >= 0 && dest < rows.length) {
    [next[index], next[dest]] = [next[dest], next[index]];
  }
  return next;
}

export interface Observed {
  revision: number;
  accounts: Record<
    string,
    { decisions: number; last_target: string; last_set?: string }
  >;
}
export const stats = () => get<Observed>("/policy/stats");
