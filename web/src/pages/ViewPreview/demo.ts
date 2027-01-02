export type Role = "parent" | "child";
export type Decision = "approved" | "rejected";
export type Result = Decision | "forbidden" | "expired" | "duplicate";

// Only the owner of this page instance can create/reset its local demo.
// Source JSON cannot supply a role, deadline, balance, or action payload.
export function createDemo(now = Date.now()) {
  const deadline = now + 5 * 60_000;
  let decision: Decision | undefined;
  return {
    get decision() {
      return decision;
    },
    decide(role: Role, action: string, time = Date.now()): Result {
      if (role !== "parent" || !["A12.approve", "A12.reject"].includes(action))
        return "forbidden";
      if (decision) return "duplicate";
      if (time >= deadline) return "expired";
      decision = action === "A12.approve" ? "approved" : "rejected";
      return decision;
    },
  };
}
