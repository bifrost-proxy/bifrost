import { expect, it } from "vitest";
import { appPath, selectApp } from "./routes";
const a = {
  plugin: "family",
  id: "home",
  space: "demo",
  enabled: true,
  revision: 0,
  title: "My family",
  generation: "g",
};
const b = { ...a, id: "second" };
const c = { ...a, id: "other", plugin: "other" };
it("opens only the correct authorized app and keeps legacy instances", () => {
  expect(appPath({ ...a }, "cards")).toBe("/apps/family/home/cards");
  expect(selectApp([a, c], "family").item).toBe(a);
  expect(selectApp([a, b, c], "family").item).toBeUndefined();
  expect(selectApp([a, b, c], "family").options).toEqual([a, b]);
  expect(selectApp([a, c], "family", "other").unavailable).toBe(true);
  expect(selectApp([{ ...a, enabled: false }], "family").unavailable).toBe(
    true,
  );
  expect(selectApp([b], "family", "home").unavailable).toBe(true);
  expect(selectApp([a], undefined, "home").item).toBe(a);
  expect(selectApp([a]).item).toBeUndefined();
});
