import { describe, expect, it } from "vitest";
import {
  effectiveGroupReplyInThread,
  effectiveOwnerAuthEnabled,
  effectiveProviderMode,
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
