import { describe, expect, it, vi } from "vitest";
import { buildBusinessAppUrl, launchBusinessApp } from "./launch";
import * as runtime from "../../runtime";

describe("plugin standalone business app launch", () => {
  const item = { plugin: "family", id: "home" };

  it("uses same-origin openBusiness login and navigates on Web", async () => {
    const loginWeb = vi.fn().mockResolvedValue(undefined);
    const openExternal = vi.fn().mockResolvedValue(undefined);
    const navigate = vi.fn();

    const result = await launchBusinessApp(item, "member-secret-token", {
      isDesktop: () => false,
      buildUrl: () => "https://admin.example.test/_bifrost/apps/family/home",
      loginWeb,
      openExternal,
      navigate,
    });

    expect(result).toEqual({
      mode: "web",
      url: "https://admin.example.test/_bifrost/apps/family/home",
    });
    expect(loginWeb).toHaveBeenCalledWith(
      "family",
      "home",
      "member-secret-token",
    );
    expect(navigate).toHaveBeenCalledWith(
      "https://admin.example.test/_bifrost/apps/family/home",
    );
    expect(openExternal).not.toHaveBeenCalled();
  });

  it("hands off to the backend origin in the external browser on Desktop without posting to Tauri asset origin", async () => {
    const loginWeb = vi.fn().mockResolvedValue(undefined);
    const openExternal = vi.fn().mockResolvedValue(undefined);
    const navigate = vi.fn();

    const result = await launchBusinessApp(item, "member-secret-token", {
      isDesktop: () => true,
      buildUrl: () => "http://127.0.0.1:9900/_bifrost/apps/family/home",
      loginWeb,
      openExternal,
      navigate,
    });

    expect(result).toEqual({
      mode: "desktop",
      url: "http://127.0.0.1:9900/_bifrost/apps/family/home",
    });
    expect(openExternal).toHaveBeenCalledWith(
      "http://127.0.0.1:9900/_bifrost/apps/family/home",
    );
    expect(openExternal.mock.calls[0][0]).not.toContain("member-secret-token");
    expect(loginWeb).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
  });

  it("builds the backend URL via runtime.buildBackendUrl", () => {
    const spy = vi
      .spyOn(runtime, "buildBackendUrl")
      .mockReturnValue("http://127.0.0.1:19900/_bifrost/apps/family/home");

    expect(buildBusinessAppUrl(item)).toBe(
      "http://127.0.0.1:19900/_bifrost/apps/family/home",
    );
    expect(spy).toHaveBeenCalledWith("/apps/family/home");
    spy.mockRestore();
  });

  it("propagates errors from external browser handoff on Desktop and login failure on Web", async () => {
    await expect(
      launchBusinessApp(item, "secret", {
        isDesktop: () => true,
        buildUrl: () => "http://127.0.0.1:9900/_bifrost/apps/family/home",
        openExternal: vi.fn().mockRejectedValue(new Error("shell open failed")),
      }),
    ).rejects.toThrow("shell open failed");

    const navigate = vi.fn();
    await expect(
      launchBusinessApp(item, "secret", {
        isDesktop: () => false,
        buildUrl: () => "http://127.0.0.1:9900/_bifrost/apps/family/home",
        loginWeb: vi.fn().mockRejectedValue(new Error("unauthorized")),
        navigate,
      }),
    ).rejects.toThrow("unauthorized");
    expect(navigate).not.toHaveBeenCalled();
  });
});
