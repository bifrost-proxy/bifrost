import type { Grant } from "../../../api/remoteInvoke";

// Keep the original IDs even while policies are loading, disabled or removed.
// Only an explicit edit may replace a selected policy.
export function selectedShellPolicies(grant: Pick<Grant, "policy_binding">) {
  const binding = grant.policy_binding;
  return binding?.mode === "selected" && Array.isArray(binding.policy_ids)
    ? binding.policy_ids.filter((id): id is string => typeof id === "string")
    : [];
}
