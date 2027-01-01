import type { Api, Fields, Instance, Receipt } from "./model";

export interface ApprovalRule {
  action: string;
  permission: string;
  compensate?: string;
  ttl: number;
  can_request: boolean;
  can_review: boolean;
  can_undo: boolean;
}

export interface Ticket {
  id: string;
  action: string;
  member?: string;
  status: string;
  input?: Fields;
  revision: number;
  expires: number;
  external: boolean;
  can_review: boolean;
  can_undo: boolean;
  can_execute: boolean;
  can_cancel: boolean;
}

export interface Preview extends Ticket {
  digest: string;
  output: Fields;
}

// The iframe can name a declared action and supply its input. Only the host
// creates the key, displays the preview, and chooses the approval command.
export async function requestApproval(
  api: Api,
  item: Instance,
  action: string,
  input: Fields,
  key: string,
  confirm: (quote: Preview) => Promise<boolean>,
): Promise<Receipt | undefined> {
  const draft = {
    op: "approval",
    instance: item.id,
    revision: item.revision,
    generation: item.generation,
    action,
    input,
    key,
  };
  const quote = await api<Preview>({ ...draft, command: "preview" });
  if (quote.status !== "preview" || !quote.digest)
    throw Error("Invalid preview");
  if (!(await confirm(quote))) return;
  const t = await api<Ticket>({
    ...draft,
    command: "request",
    digest: quote.digest,
  });
  return { output: { approval: t.id, status: t.status }, revision: t.revision };
}
