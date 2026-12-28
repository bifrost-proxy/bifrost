export type AiModulePath = "/ai" | "/ai/channels" | "/ai/agents" | "/ai/runs";

export function resolveLegacyAiDestination(
  params: URLSearchParams,
): AiModulePath | null {
  const view = params.get("view");
  const section = params.get("aiSection");
  const settings = params.get("settings");

  if (
    view === "im" ||
    settings === "im" ||
    section?.startsWith("im-gateway-")
  ) {
    return "/ai/channels";
  }
  if (
    view === "chat" ||
    params.has("session") ||
    params.has("historyPath") ||
    section === "agent-chat"
  ) {
    return "/ai/runs";
  }
  if (
    view === "settings" ||
    settings === "agent" ||
    section?.startsWith("agent-")
  ) {
    return "/ai/agents";
  }
  return null;
}

export function resolveLegacyAiRedirect(
  params: URLSearchParams,
): string | null {
  const destination = resolveLegacyAiDestination(params);
  if (!destination) return null;

  const next = new URLSearchParams();
  if (destination === "/ai/runs") {
    const session = params.get("session");
    if (session) next.set("q", session);
  }
  return `${destination}${next.size ? `?${next.toString()}` : ""}`;
}
