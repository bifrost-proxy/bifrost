import { afterEach, expect, it, vi } from "vitest";
import { appRequest, connect, openBusiness } from "./api";
vi.mock("../services/clientId", () => ({ getClientId: () => "test" }));
afterEach(() => vi.unstubAllGlobals());
it("sends the member key only at center login and binds subsequent writes to one session", async () => {
  const fetchMock = vi.fn(async (url: string, _opts: RequestInit) =>
    Response.json(
      url.endsWith("csrf") ? { csrf_token: "csrf" } : { id: "session" },
    ),
  );
  vi.stubGlobal("fetch", fetchMock);
  await openBusiness("family", "home", "private");
  await connect("family", "session")({ op: "list" });
  expect(fetchMock.mock.calls).toHaveLength(4);
  const actions = fetchMock.mock.calls.filter(([url]) =>
    url.endsWith("/plugins/app"),
  );
  expect(actions[0][1].headers).toMatchObject({
    "X-Bifrost-Plugin": "private",
  });
  expect(JSON.stringify(fetchMock.mock.calls.slice(2))).not.toContain(
    "private",
  );
  expect(actions[1][1]).toMatchObject({
    credentials: "same-origin",
    redirect: "error",
    cache: "no-store",
    headers: { "X-Bifrost-App-Session": "session", "X-Bifrost-CSRF": "csrf" },
  });
  expect(JSON.parse(String(actions[1][1].body))).toEqual({
    plugin: "family",
    request: { command: "invoke", operation: { op: "list" } },
  });
});
it("does not post a code without CSRF or retry a failed claim", async () => {
  const request = () =>
    appRequest("family", { command: "claim", code: "once" });
  const mock = vi
    .fn()
    .mockResolvedValueOnce(Response.json({}))
    .mockResolvedValueOnce(Response.json({ csrf_token: "csrf" }))
    .mockResolvedValueOnce(new Response("", { status: 403 }));
  vi.stubGlobal("fetch", mock);
  await expect(request()).rejects.toThrow("校验");
  expect(mock).toHaveBeenCalledTimes(1);
  await expect(request()).rejects.toThrow("失效");
  expect(mock).toHaveBeenCalledTimes(3);
});
