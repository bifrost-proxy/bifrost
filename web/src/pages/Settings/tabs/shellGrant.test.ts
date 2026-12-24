import { expect, it } from "vitest";
import { selectedShellPolicies } from "./shellGrant";

it("keeps the original binding when editing after policy changes", () => {
  const grant = {
    shell_policy_set_version_snapshot: 3,
    policy_binding: { mode: "selected", policy_ids: ["original", "disabled"] },
  };
  expect(selectedShellPolicies(grant)).toEqual(["original", "disabled"]);
});

it("does not turn all policies into a fixed selection", () => {
  expect(selectedShellPolicies({ policy_binding: { mode: "all" } })).toEqual(
    [],
  );
  expect(selectedShellPolicies({ policy_binding: null })).toEqual([]);
});

it("ignores malformed IDs without substituting a default policy", () => {
  expect(
    selectedShellPolicies({
      policy_binding: { mode: "selected", policy_ids: [null, 1, "limited"] },
    }),
  ).toEqual(["limited"]);
});
