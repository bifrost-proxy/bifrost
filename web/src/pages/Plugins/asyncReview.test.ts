import { expect, it } from "vitest";
import { approval } from "./asyncReview";

const review = {
  instance: "a",
  generation: "g",
  confirm: "one",
  capability: { id: "send", kind: "notify", resource: "inbox", action: "post" },
};
it("binds a grant to the current instance and generation", () => {
  expect(approval("b", "g", review)).toBeUndefined();
  expect(approval("a", "old", review)).toBeUndefined();
  expect(approval("a", "g", review)).toEqual({
    op: "jobs",
    command: "grant",
    instance: "a",
    capability: "send",
    confirm: "one",
  });
});
it("does not accept a command, resource or confirmation from a job payload", () => {
  const job = {
    ...review,
    id: "j",
    status: "pending",
    input: { op: "install", confirm: "other" },
  };
  expect(approval("a", "g", job)).toEqual({
    op: "jobs",
    command: "approve",
    instance: "a",
    job: "j",
    confirm: "one",
  });
  expect(approval("a", "g", { ...job, status: "failed" })).toBeUndefined();
  expect(approval("a", "g", { ...job, confirm: undefined })).toBeUndefined();
});
it("carries only the reviewed Manager lifetime into a grant", () => {
  const scoped = { ...review, delegate_seconds: 3600 };
  expect(approval("a", "g", scoped)).toMatchObject({
    command: "grant",
    delegate_seconds: 3600,
  });
  expect(
    approval("a", "g", { ...scoped, delegate_seconds: null }),
  ).not.toHaveProperty("delegate_seconds");
  expect(
    approval("a", "g", { ...scoped, id: "j", status: "pending" }),
  ).not.toHaveProperty("delegate_seconds");
});
