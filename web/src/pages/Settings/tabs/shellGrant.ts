import type { Grant, RemoteShellSet } from "../../../api/remoteInvoke";

type ShellGrant = Pick<
  Grant,
  | "status"
  | "grant_scope"
  | "shell_policy_set_version_snapshot"
  | "policy_binding"
>;

export function shellGrantState(
  grant: ShellGrant,
  config: RemoteShellSet | null,
) {
  const snapshot = grant.shell_policy_set_version_snapshot;
  const binding = grant.policy_binding;
  const ids =
    binding?.mode === "selected" && Array.isArray(binding.policy_ids)
      ? binding.policy_ids.filter((id): id is string => typeof id === "string")
      : [];
  const selected = config
    ? ids.filter((id) => config.policies.some((p) => p.enabled && p.id === id))
    : ids;
  const stale =
    grant.status === "active" &&
    grant.grant_scope !== "remote_query" &&
    config != null &&
    ((snapshot != null && snapshot !== config.version) ||
      selected.length !== ids.length);
  return { stale, selected };
}
