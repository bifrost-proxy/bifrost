const messages = {
  sync: "Profile sync · active / target",
  sync_checking: "Checking",
  sync_off: "Off",
  sync_rules_only: "Rules only",
  sync_testing: "Testing",
  sync_applied: "Applied",
  sync_rejected: "Rejected",
  sync_rolled_back: "Rolled back",
  sync_retrying: "Retrying",
  sync_legacy: "Legacy",
  sync_failed: "Failed",
  sync_unchanged: "Unchanged",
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
  systemSubtitle:
    "Managing profiles for this device’s system service. Importing keeps the current connection intact.",
  boot: "Connect at system startup",
  local: "Personal mode",
  online: "Running",
  unreachable: "Unavailable",
  serviceHelp:
    "Enable the system service for adapter permissions and connections at startup.",
  runningHelp:
    "The service continues running after Bifrost closes. Disconnect to return to personal profiles.",
  repairHelp:
    "Check that the service is running or authorize access again. Personal profiles are unchanged.",
  enable: "Enable system service",
  repair: "Authorize again",
  continue: "Enable service and connect",
  setupAsk:
    "Allow local Toolbox access to the VPN service? Initial setup may require administrator approval.",
  copy: "Copy {name} and its current settings to the service. Keep the personal copy.",
  copyConnect:
    "Copy {name} and its settings to the service and retry the connection. Keep the personal copy.",
  existing: "Use existing service profiles",
  existingAsk:
    "Switch to the service without copying personal profiles? Administrator approval may be needed.",
  personal: "Use personal profiles",
  enabled: "Now using the system service.",
  conflict:
    "A service profile with this name already exists. Nothing was overwritten. Select “Use existing service profiles”.",
  permission:
    "Additional permissions are needed. Enable the service to continue connecting.",
  handshake: "Last handshake",
  seconds: "{count} s ago",
  dns: "Private DNS",
  ready: "Ready",
  traffic: "Private upload / download",
  retries: "Reconnects",
  services: "Private services",
  none: "No visible services",
  peers: "Visible devices",
  pending: "Connect after import",
  partial:
    "Imported, but the connection could not start. Check local permissions.",
  systemError: "Authorization was canceled or the service is unavailable.",
};

export default messages;
