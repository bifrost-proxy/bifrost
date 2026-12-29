const messages = {
  manual: "Manual",
  timer: "Scheduled",
  startup: "First connection",
  nodeChange: "Outbound changed",
  ruleChange: "Rule changed",
  selectionChange: "Selection changed",
  autoInterval: "Effective update interval",
  sourceInterval: "Requested interval",
  live: "Session rules and outbounds",
  refreshRules: "Refresh rules",
  testNow: "Test now",
  applied: "Last applied",
  refreshFailed: "Update failed. Previous rules are still active.",
  updating: "Updating",
  sessionHint:
    "Session only. Disabling a rule may change where new traffic goes.",
  rules: "Rules",
  changeRoute: "Change routing for this session?",
  gatewayError:
    "The gateway is unreachable. No routes were installed. Check the address and network.",
  title: "Local VPN client",
  subtitle:
    "Manage personal profiles on this device. Importing a file keeps the current connection intact.",
  remote:
    "Open Toolbox on the device running Bifrost using its loopback address. Remote sessions cannot manage local VPN profiles.",
  offline:
    "Cannot read local VPN profiles. Check that the local core is running and up to date.",
  retry: "Retry",
  import: "Import profile",
  drop: "Choose a file or drop it here",
  format:
    "Compatible sing-box .bpf and .json files, one at a time up to 1 MiB.",
  badFile: "Select one non-empty .bpf or .json file up to 1 MiB.",
  duplicate:
    "This profile already exists. Choose a different local name and retry.",
  incompatible:
    "Import failed. Check the file, protocol, routing and DNS compatibility.",
  name: "Local name",
  badName: "Use 1–64 ASCII letters, digits, underscores or hyphens.",
  cancel: "Cancel",
  imported: "Imported {name}",
  profiles: "Profiles and routing",
  empty: "Import a profile to configure routing.",
  profileLabel: "Profile",
  mode: "Routing mode",
  private: "Private network only",
  profile: "Profile rules",
  smart: "Smart routing",
  global: "Global proxy",
  direct: "Direct networks (comma-separated CIDRs)",
  inbound: "Private inbound access",
  only: "Outbound connections only",
  ports: "Allowed {protocol} ports",
  aclHint:
    "Empty lists only allow fully authorized peers. System firewall rules still apply.",
  badPorts: "Use integer ports from 1 to 65535.",
  auto: "Connect when the personal manager starts",
  save: "Save profile",
  saved: "Saved",
  connect: "Connect",
  disconnect: "Disconnect",
  reconnect: "Reconnect",
  remove: "Remove profile",
  removeAsk: "Remove {name} from this device? The source file will be kept.",
  switch: "Switch",
  switchAsk: "Disconnect and switch to {name}?",
  confirmConnect:
    "Connecting may change system routes and affect another VPN. Continue?",
  failed:
    "Operation failed. Check settings, network permissions and connection status.",
  status: "Connection status",
  connected: "Connected",
  connecting: "Connecting",
  disconnected: "Disconnected",
  reconnecting: "Reconnecting",
  adapter: "Adapter",
  address: "Virtual address",
  protocol: "Gateway protocol",
  service: "System service",
  serviceHelp:
    "Creating an adapter may require administrator access. For boot connections, import into the separate system manager. Personal profiles are not copied.",
  open: "Authorize and open system manager",
  setupAsk:
    "Request administrator access to install or open the local VPN service?",
  opened: "Requested the system manager.",
  pending: "Connect after import",
  partial:
    "Imported, but the connection could not start. Check local permissions.",
  systemError: "Authorization was canceled or the service is unavailable.",
};

export default messages;
