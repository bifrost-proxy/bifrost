import { describe, expect, it } from "vitest";
import {
  effectiveGroupReplyInThread,
  effectiveGroupThreadAutoFollow,
  effectiveNonOwnerDmPolicy,
  effectiveOwnerAuthEnabled,
  effectiveManagerSessionScope,
  effectiveProviderMode,
  effectiveSecurityMode,
  effectiveWorkspaceAllowedPaths,
  selectableRunnerIds,
  type ExternalCliGatewayConfig,
} from "./imGateway";

describe("Runner selection after browser Runner retirement", () => {
  it("keeps supported Runners and leaves retired records available for migration", () => {
    const config = {
      defaultRunnerId: "web",
      runners: Object.fromEntries(
        ["codex", "traex", "claude_code", "custom_cli", "chatgpt_web", "gpt-web"].map(
          (adapter) => [adapter, { enabled: true, adapter, adapterConfig: {} }],
        ),
      ),
      channels: {},
    } as ExternalCliGatewayConfig;
    expect(selectableRunnerIds(config)).toEqual(["claude_code", "codex", "custom_cli", "traex"]);
    expect(config.defaultRunnerId).toBe("web");
    expect(config.runners.chatgpt_web.adapter).toBe("chatgpt_web");
  });
});

describe("effectiveProviderMode", () => {
  it("defaults to manager mode unless explicitly configured as direct", () => {
    expect(effectiveProviderMode(undefined)).toBe("manager");
    expect(effectiveProviderMode({})).toBe("manager");
    expect(effectiveProviderMode({ agent_config: {} })).toBe("manager");
    expect(effectiveProviderMode({ agent_config: { mode: "manager" } })).toBe("manager");
    expect(effectiveProviderMode({ agent_config: { mode: "direct" } })).toBe("direct");
  });
});

describe("effectiveOwnerAuthEnabled", () => {
  it("defaults to true unless explicitly set to false", () => {
    expect(effectiveOwnerAuthEnabled(undefined)).toBe(true);
    expect(effectiveOwnerAuthEnabled({})).toBe(true);
    expect(effectiveOwnerAuthEnabled({ owner_auth_enabled: true })).toBe(true);
    expect(effectiveOwnerAuthEnabled({ owner_auth_enabled: false })).toBe(false);
  });
});

describe("effectiveGroupReplyInThread", () => {
  it("defaults to true unless explicitly disabled", () => {
    expect(effectiveGroupReplyInThread(undefined)).toBe(true);
    expect(effectiveGroupReplyInThread({})).toBe(true);
    expect(effectiveGroupReplyInThread({ agent_config: {} })).toBe(true);
    expect(effectiveGroupReplyInThread({ agent_config: { group_reply_in_thread: true } })).toBe(
      true,
    );
    expect(effectiveGroupReplyInThread({ agent_config: { group_reply_in_thread: false } })).toBe(
      false,
    );
  });
});

describe("effectiveGroupThreadAutoFollow", () => {
  it("defaults safely to mention_only lightweight and normalizes overrides", () => {
    expect(effectiveGroupThreadAutoFollow(undefined)).toEqual({
      policy: "mention_only",
      triage_mode: "lightweight",
      debounce_ms: 2000,
      confidence_threshold: 0.7,
      idle_ttl_hours: 24,
      allow_non_owner_worker_relay: false,
    });
    expect(
      effectiveGroupThreadAutoFollow({
        group_thread_auto_follow: {
          policy: "auto_selective",
          triage_mode: "direct_no_action",
          debounce_ms: 99999,
          confidence_threshold: 1.5,
          idle_ttl_hours: 0,
          allow_non_owner_worker_relay: true,
        },
      }),
    ).toEqual({
      policy: "auto_selective",
      triage_mode: "direct_no_action",
      debounce_ms: 30000,
      confidence_threshold: 1,
      idle_ttl_hours: 1,
      allow_non_owner_worker_relay: true,
    });
  });
});


describe("effectiveNonOwnerDmPolicy", () => {
  it("defaults to deny and honors explicit policy values", () => {
    expect(effectiveNonOwnerDmPolicy(undefined)).toBe("deny");
    expect(effectiveNonOwnerDmPolicy({})).toBe("deny");
    expect(effectiveNonOwnerDmPolicy({ non_owner_dm_policy: "deny" })).toBe("deny");
    expect(effectiveNonOwnerDmPolicy({ non_owner_dm_policy: "allow" })).toBe("allow");
    expect(effectiveNonOwnerDmPolicy({ non_owner_dm_policy: "create_group" })).toBe(
      "create_group",
    );
  });
});


describe("effectiveManagerSessionScope", () => {
  it("defaults to per_conversation unless explicitly configured as unified", () => {
    expect(effectiveManagerSessionScope(undefined)).toBe("per_conversation");
    expect(effectiveManagerSessionScope({})).toBe("per_conversation");
    expect(effectiveManagerSessionScope({ agent_config: {} })).toBe("per_conversation");
    expect(
      effectiveManagerSessionScope({
        agent_config: { manager_session_scope: "per_conversation" },
      }),
    ).toBe("per_conversation");
    expect(
      effectiveManagerSessionScope({ agent_config: { manager_session_scope: "unified" } }),
    ).toBe("unified");
  });
});

describe("effectiveSecurityMode", () => {
  it("defaults to owner_manager and honors workspace_scoped and strict_application", () => {
    expect(effectiveSecurityMode(undefined)).toBe("owner_manager");
    expect(effectiveSecurityMode({})).toBe("owner_manager");
    expect(effectiveSecurityMode({ agent_config: {} })).toBe("owner_manager");
    expect(effectiveSecurityMode({ agent_config: { security_mode: "owner_manager" } })).toBe(
      "owner_manager",
    );
    expect(effectiveSecurityMode({ agent_config: { security_mode: "workspace_scoped" } })).toBe(
      "workspace_scoped",
    );
    expect(
      effectiveSecurityMode({ agent_config: { security_mode: "strict_application" } }),
    ).toBe("strict_application");
  });
});

describe("effectiveWorkspaceAllowedPaths", () => {
  it("trims, strips trailing slashes, and deduplicates paths while preserving order", () => {
    expect(effectiveWorkspaceAllowedPaths(undefined)).toEqual([]);
    expect(
      effectiveWorkspaceAllowedPaths({
        agent_config: {
          workspace_allowed_paths: ["  ", "/tmp/repo-a/", "/tmp/repo-b", "/tmp/repo-a", "/"],
        },
      }),
    ).toEqual(["/tmp/repo-a", "/tmp/repo-b", "/"]);
  });
});
