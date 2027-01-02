import { openBusiness } from "../../business/api";
import { openExternalUrl } from "../../desktop/tauri";
import { buildBackendUrl, isDesktopShell } from "../../runtime";
import type { Instance } from "./model";
import { appPath } from "./routes";

export function buildBusinessAppUrl(
  item: Pick<Instance, "plugin" | "id">,
): string {
  return buildBackendUrl(appPath(item));
}

export type LaunchBusinessResult =
  | { mode: "web"; url: string }
  | { mode: "desktop"; url: string };

export interface LaunchBusinessDeps {
  isDesktop?: () => boolean;
  buildUrl?: (item: Pick<Instance, "plugin" | "id">) => string;
  loginWeb?: (
    plugin: string,
    instance: string,
    member: string,
  ) => Promise<void>;
  openExternal?: (url: string) => Promise<void>;
  navigate?: (url: string) => void;
}

export async function launchBusinessApp(
  item: Pick<Instance, "plugin" | "id">,
  secret: string,
  deps: LaunchBusinessDeps = {},
): Promise<LaunchBusinessResult> {
  const desktop = (deps.isDesktop ?? isDesktopShell)();
  const url = (deps.buildUrl ?? buildBusinessAppUrl)(item);

  if (desktop) {
    // Tauri desktop excludes the standalone business bundle and cannot share
    // same-origin HttpOnly cookies with an external browser. Hand off cleanly
    // to the resolved backend origin without placing credentials in URLs.
    await (deps.openExternal ?? openExternalUrl)(url);
    return { mode: "desktop", url };
  }

  await (deps.loginWeb ?? openBusiness)(item.plugin, item.id, secret);
  (deps.navigate ?? ((target) => window.location.assign(target)))(url);
  return { mode: "web", url };
}
