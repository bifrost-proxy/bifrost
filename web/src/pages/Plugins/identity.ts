import type { Fields } from "./model";

export async function packageFiles(files: File[]) {
  const entries = new Map<string, File>();
  let size = 0;
  const roots = new Set<string>();
  for (const file of files) {
    const parts = file.webkitRelativePath?.split("/") ?? [];
    if (parts.length > 1) roots.add(parts.shift()!);
    const key = parts.join("/") || file.name;
    if (
      !["manifest.json", "main.js", "view.js"].includes(key) &&
      !key.startsWith("skills/")
    )
      continue;
    if (
      entries.has(key) ||
      roots.size > 1 ||
      key.includes("\\") ||
      key.split("/").some((s) => !s || s === "." || s === "..")
    )
      throw Error("Invalid or duplicate package path");
    if (
      key.startsWith("skills/") &&
      (!key.endsWith(".md") || file.size > 32768)
    )
      throw Error("Skills require Markdown files up to 32 KiB");
    entries.set(key, file);
    size += file.size;
    if (size > 1024 * 1024) throw Error("Max 1 MiB");
  }
  const manifest = entries.get("manifest.json");
  const script = entries.get("main.js");
  if (!manifest || !script)
    throw Error("Select a package with manifest.json and main.js");
  const skills: Record<string, string> = {};
  for (const [path, file] of entries)
    if (path.startsWith("skills/")) skills[path] = await file.text();
  return {
    manifest: JSON.parse(await manifest.text()),
    script: await script.text(),
    react: await entries.get("view.js")?.text(),
    ...(Object.keys(skills).length ? { skills } : {}),
  };
}

export function spaceRequest(command: string, space: string, values: Fields) {
  const body: Fields = { ...values, op: "space", command, space };
  if (command === "override" || command === "role") {
    const p = values.permissions;
    if (!p || typeof p !== "string") throw Error("Choose a permission policy");
    body.permissions =
      p === ":deny" ? [] : p === ":inherit" ? null : p.split(",");
  }
  return body;
}
