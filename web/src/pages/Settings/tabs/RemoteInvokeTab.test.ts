import { describe, expect, it } from "vitest";
import { translate, type TFunction } from "../../../i18n";
import { formatCountdown } from "./RemoteInvokeTab";

const tEn: TFunction = (key, params) => translate("en", key, params);
const tZh: TFunction = (key, params) => translate("zh-CN", key, params);

describe("formatCountdown", () => {
  it("formats a 10-minute (600s) discovery TTL countdown through expiration", () => {
    const startMs = 1_700_000_000_000;
    const expiresAt = startMs + 600_000;

    expect(formatCountdown(tEn, expiresAt, startMs)).toBe("10:00");
    expect(formatCountdown(tEn, expiresAt, startMs + 1_000)).toBe("9:59");
    expect(formatCountdown(tEn, expiresAt, startMs + 599_000)).toBe("0:01");
    expect(formatCountdown(tEn, expiresAt, expiresAt)).toBe(
      translate("en", "remoteInvoke.discovery.expired"),
    );
    expect(formatCountdown(tZh, expiresAt, expiresAt + 5_000)).toBe(
      translate("zh-CN", "remoteInvoke.discovery.expired"),
    );
  });
});
