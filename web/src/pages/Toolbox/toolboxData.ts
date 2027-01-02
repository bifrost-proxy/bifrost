import type { TranslationKey } from "../../i18n";

export type ToolboxAccent = "teal" | "blue" | "amber";

export type ToolboxToolId =
  | "values"
  | "plugins"
  | "scripts"
  | "replay"
  | "devtools"
  | "vpn-client"
  | "policy"
  | "remote-invoke"
  | "automation"
  | "view-preview"
  | "ai";

export interface ToolboxToolItem {
  id: ToolboxToolId;
  to: string;
  titleKey: TranslationKey;
  descriptionKey: TranslationKey;
  tag: string;
  accent: ToolboxAccent;
  subTags?: string[];
}

export interface ToolboxGroup {
  id: "proxy-debug" | "remote-ai";
  titleKey: TranslationKey;
  subtitleKey: TranslationKey;
  tools: ToolboxToolItem[];
}

export const TOOLBOX_ROUTE_PREFIXES = [
  "/toolbox",
  "/values",
  "/scripts",
  "/replay",
  "/devtools",
  "/vpn-client",
  "/policy",
  "/remote-invoke",
  "/automation",
  "/ai",
  "/view-preview",
  "/plugins",
] as const;

export function isToolboxRoute(pathname: string): boolean {
  return TOOLBOX_ROUTE_PREFIXES.some(
    (prefix) => pathname === prefix || pathname.startsWith(`${prefix}/`),
  );
}

export const TOOLBOX_GROUPS: ToolboxGroup[] = [
  {
    id: "proxy-debug",
    titleKey: "toolbox.group.proxyDebug.title",
    subtitleKey: "toolbox.group.proxyDebug.subtitle",
    tools: [
      {
        id: "values",
        to: "/values",
        titleKey: "toolbox.tool.values.title",
        descriptionKey: "toolbox.tool.values.description",
        tag: "KV",
        accent: "teal",
      },
      {
        id: "scripts",
        to: "/scripts",
        titleKey: "toolbox.tool.scripts.title",
        descriptionKey: "toolbox.tool.scripts.description",
        tag: "JS",
        accent: "blue",
      },
      {
        id: "replay",
        to: "/replay",
        titleKey: "toolbox.tool.replay.title",
        descriptionKey: "toolbox.tool.replay.description",
        tag: "HTTP",
        accent: "teal",
      },
      {
        id: "devtools",
        to: "/devtools",
        titleKey: "toolbox.tool.devtools.title",
        descriptionKey: "toolbox.tool.devtools.description",
        tag: "DOM",
        accent: "blue",
      },
      {
        id: "vpn-client",
        to: "/vpn-client",
        titleKey: "toolbox.tool.vpnClient.title",
        descriptionKey: "toolbox.tool.vpnClient.description",
        tag: "TUN",
        accent: "teal",
      },
      {
        id: "policy",
        to: "/policy",
        titleKey: "toolbox.tool.policy.title",
        descriptionKey: "toolbox.tool.policy.description",
        tag: "VPN",
        accent: "amber",
      },
    ],
  },
  {
    id: "remote-ai",
    titleKey: "toolbox.group.remoteAi.title",
    subtitleKey: "toolbox.group.remoteAi.subtitle",
    tools: [
      {
        id: "remote-invoke",
        to: "/remote-invoke",
        titleKey: "toolbox.tool.remoteInvoke.title",
        descriptionKey: "toolbox.tool.remoteInvoke.description",
        tag: "RELAY",
        accent: "blue",
      },
      {
        id: "automation",
        to: "/automation",
        titleKey: "toolbox.tool.automation.title",
        descriptionKey: "toolbox.tool.automation.description",
        tag: "LOCAL",
        accent: "amber",
      },
      {
        id: "ai",
        to: "/ai",
        titleKey: "toolbox.tool.ai.title",
        descriptionKey: "toolbox.tool.ai.description",
        tag: "AI",
        accent: "teal",
        subTags: ["Manager", "IM", "Agents"],
      },
      {
        id: "view-preview",
        to: "/view-preview",
        titleKey: "toolbox.tool.viewPreview.title",
        descriptionKey: "toolbox.tool.viewPreview.description",
        tag: "JSON",
        accent: "blue",
      },
      {
        id: "plugins",
        to: "/plugins",
        titleKey: "toolbox.tool.plugins.title",
        descriptionKey: "toolbox.tool.plugins.description",
        accent: "blue",
        tag: "JS",
        subTags: ["QuickJS", "React"],
      },
    ],
  },
];
