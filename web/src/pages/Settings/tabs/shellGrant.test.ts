import { expect, it } from "vitest";
import { shellGrantState } from "./shellGrant";

const grant = {
  status: "active",
  grant_scope: "remote_shell_interactive",
  shell_policy_set_version_snapshot: 3,
  policy_binding: { mode: "selected", policy_ids: ["ssh-key-full-access"] },
};
const config = {
  version: 4,
  schema_version: 1,
  profiles: [],
  policies: [
    { id: "full-access", name: "Full Access", enabled: true, metadata: {} },
  ],
};

it("requires explicit selection after a policy replacement", () => {
  expect(shellGrantState(grant, config)).toEqual({ stale: true, selected: [] });
});

it("requires confirmation even if the bound policy ID survived a version change", () => {
  const updated = {
    ...grant,
    policy_binding: { mode: "selected", policy_ids: ["full-access"] },
  };
  expect(shellGrantState(updated, config)).toEqual({
    stale: true,
    selected: ["full-access"],
  });
  expect(
    shellGrantState(
      { ...updated, shell_policy_set_version_snapshot: 4 },
      config,
    ).stale,
  ).toBe(false);
});

it("drops disabled policies without selecting replacements", () => {
  const policy = {
    ...config.policies[0],
    id: "ssh-key-full-access",
    enabled: false,
  };
  expect(
    shellGrantState(grant, { ...config, version: 3, policies: [policy] }),
  ).toEqual({ stale: true, selected: [] });
});

it("does not flag query-only, removed or not yet loaded grants", () => {
  expect(
    shellGrantState({ ...grant, grant_scope: "remote_query" }, config).stale,
  ).toBe(false);
  expect(shellGrantState({ ...grant, status: "removed" }, config).stale).toBe(
    false,
  );
  expect(shellGrantState(grant, null)).toEqual({
    stale: false,
    selected: ["ssh-key-full-access"],
  });
});
