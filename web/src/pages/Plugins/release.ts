import type { Fields } from "./model";

export type Candidate =
  | { op: "install"; package: Fields }
  | {
      op: "release";
      artifact: { payload: string; publisher: string; signature: string };
    };

export function preview(candidate: Candidate) {
  const pkg =
    candidate.op === "release"
      ? JSON.parse(candidate.artifact.payload)
      : candidate.package;
  const m = pkg?.manifest;
  if (
    typeof m?.id !== "string" ||
    typeof m.version !== "string" ||
    !Array.isArray(m.permissions)
  )
    throw Error("Invalid plugin manifest");
  return {
    id: m.id as string,
    version: m.version as string,
    permissions: m.permissions,
    mounts: m.mounts,
    migrations: m.migrations,
    capabilities: m.capabilities,
    dependencies: m.dependencies,
    actions: m.actions?.map(({ id, permission, mode }: Fields) => ({
      id,
      permission,
      mode,
    })),
  };
}

export function reviewed(
  candidate: Candidate,
  publisher: string,
  digest: string,
  confirmed: boolean,
): Fields {
  const review = {
    replace_digest: digest.trim() || undefined,
    confirm_permissions: confirmed,
  };
  if (candidate.op === "release") {
    if (!publisher.trim() || publisher.trim() !== candidate.artifact.publisher)
      throw Error("Trusted publisher key required");
    return {
      op: "release",
      artifact: candidate.artifact,
      publisher: publisher.trim(),
      ...review,
    };
  }
  return { op: "install", package: candidate.package, ...review };
}
