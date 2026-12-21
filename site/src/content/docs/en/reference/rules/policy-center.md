---
title: "Policy Center"
description: "Issue device accounts, bind routes by protocol/account, serve sing-box rule sets, roll back revisions, and run QUIC diagnostics."
editLink: false
---

> This page is automatically synced from `docs-en/rules/policy-center.md`.
> **English** | [中文](../../../reference/rules/policy-center)

# Policy Center

Open Settings → Policies in WebUI or use the CLI. Both use the admin API at `/_bifrost/api/policy`. Edits stay in a draft until publication. New connections pick up the published revision. Store only credential references here. Keep secrets and subscription tokens out of the document.

## Issue a device account

Open **Settings → Proxy → Protocol listeners** to see the main proxy port and live status, transport, port and bind address for HTTPS, TUIC, Hysteria 2, WireGuard, Trojan and Shadowsocks. The view refreshes every 15 seconds. Inactive entries omit default ports. Failed reads show **Unknown**. A bound socket does not guarantee public connectivity.

Select **Run check** on a listening Hysteria 2 or TUIC row. Refresh only reads listener status. A client on the server checks loopback reachability, QUIC/TLS, authentication, TCP echo and UDP echo. Each step shows its own result. A passing step includes the local elapsed time. Steps without evidence stay **Unknown**. Other devices and internet access require separate verification.

Before startup, set `BIFROST_HYSTERIA2_PROBE_USER` to a dedicated enabled test account ID and `BIFROST_TUIC_PROBE_USER` to a dedicated TUIC test account's lowercase UUID. Configure either independently. Keep passwords out of these fields. Without a matching account, the check stops after the handshake. Listeners bound only to a non-loopback interface cannot run this local check.

Single-password Hysteria 2 startup accounts have no ID. For a full check, create a dedicated test account in Policies or use a named account from `BIFROST_HYSTERIA2_USERS`. The admin endpoint `POST /_bifrost/api/config/vpn/quic/diagnose` only accepts `{"protocol":"hysteria2"}` or `{"protocol":"tuic"}`. Browser requests require a same-origin CSRF token. Refresh the list if the listener changes. Keep credentials and destinations out of the request.

Checks respect account permissions and count toward account usage. TCP and UDP use temporary loopback echo ports. A denial, address rewrite or upstream proxy blocks that echo. The check never switches exits. Only one check per listener may run at a time, with at least five seconds between starts. A timeout only means that a reply did not arrive within the deadline.

Use **QR & files** on an existing row to export the same credentials again after a reload or restart. Startup accounts remain read-only. Named TUIC, Hysteria 2, Trojan and multi-user Shadowsocks startup accounts with available credentials require a published `auto` binding for their protocol and account ID to authorize rule downloads. Create a separate device account for anonymous listeners, startup WireGuard peers without client credentials or single-user Shadowsocks.

Open **Settings → Policies → Accounts** on the loopback admin page. Use an SSH local forward to administer a remote instance. Choose **New account**, name the device, then select a protocol and server exit. **Policy rules** follows published routes. A fixed node or **Server direct** changes the exit only for traffic that enters the tunnel.

Use one account per device. Active TUIC, Hysteria 2, Trojan, multi-user Shadowsocks 2022 AES and WireGuard listeners are supported. WireGuard also requires an existing TUIC listener on the same host. Its separate TUIC credential permits rule downloads only. Startup accounts are read-only here. Adjust their exits in **Bindings**. Creation, disabling, reset and deletion take effect immediately. Reimport after a reset. Traffic totals cover the current process lifetime. The table shows the last client IP and estimates WireGuard presence from activity in the last three minutes.

Choose **QR & files**, check the public host and click **Generate profile**. Use the scanner in sing-box for Apple or send a private copy of the `.bpf` or `.json` file. All three contain the same credentials. Reset the account after disclosure. The sing-box 1.14 profile defaults to direct connections. Only listed destinations use the tunnel. Five rule sets refresh every 15 minutes over the authenticated tunnel at `rules.bifrost.invalid`. Publish inline entries for this feed. Remote SRS-only sets have no inline entries.

## Account policies

Under Shared plans, add ordered domain suffix or IP/CIDR rules. Under Account policies, select an authenticated identity, attach a plan and optionally add overrides. Save the draft, validate and publish. Each field uses the first match in account order, then plan order, then template defaults. A plan does not grant access. Bootstrap TUIC users require an auto binding. Fixed exits take precedence on the server. Existing clients keep the five shared feeds. Import the new template once for account rules.

Save these objects as plan.json and account.json. Replace phone-id with the actual account ID, without a password.

```json
{"id":"family","rules":[{"pattern":"example.org","target":"gateway","dns":"global","no_quic":true},{"pattern":"192.0.2.7","target":"reject"}]}
```

```json
{"protocol":"tuic","user":"phone-id","plan":"family","rules":[{"pattern":"voice.example.org","target":"local","dns":"system","ipv4_only":true,"no_quic":false}]}
```

```bash
bifrost policy show
bifrost policy put plans plan.json --revision 4
bifrost policy put assignments account.json --revision 5
bifrost policy stats
bifrost policy history
bifrost policy rollback 4 --revision 6
```

Use actual revisions. Each put publishes one complete record. Use policy publish for an atomic document update. Each plan or account allows 256 unique patterns. Targets are local (on-device), gateway (proxy), reject, direct (gateway egress), or an existing node ID. DNS accepts cn, global, system or fakeip. An explicit real resolver overrides FakeIP. ipv4_only suppresses AAAA, HTTPS and SVCB at the account layer. False clears a plan restriction without changing template defaults. DNS controls require domains. no_quic affects UDP 443 only. Default networks and noncanonical CIDRs are rejected.

Authenticated streams select a role via the policy parameter. Requests cannot specify another identity. Keep private rules outside shared sets. Rule delivery shows per-role response times and revisions since startup, including 304. Independent pulls can briefly mix revisions and cannot confirm activation. Revocation stops later pulls without erasing cached rules. Credentials, DNS addresses and OS-level TUN exclusions stay local.

## Register an existing gateway

Configure named Trojan or Shadowsocks 2022 users using the [proxy setup guide](./proxy-setup). Set `BIFROST_PROXY_SG_ENDPOINT`, `BIFROST_PROXY_SG_PASSWORD` and `BIFROST_PROXY_SG_PIN` on the gateway. Replace the example host with the configured endpoint and avoid forwarding loops. Listener and authentication changes require a restart.

Save this example as policy.json or paste it into the JSON editor. It binds three distinct accounts to one device.

```json
{
  "nodes": [{"id":"sg","endpoint":"trojan://sg.example.org:8443","credential":"SG"}],
  "sets": [
    {"id":"media","entries":["video.example.org"],"srs":"https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-tiktok.srs"},
    {"id":"cn","srs":"https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-cn.srs"},
    {"id":"cn-ip","srs":"https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/geoip-cn.srs"}
  ],
  "groups": [
    {"id":"video","mode":"select","options":["auto","direct","sg"],"default":"sg"},
    {"id":"domestic","mode":"fixed","options":["local"],"default":"local"}
  ],
  "routes": [
    {"set":"media","group":"video","transport":"fakeip-tcp"},
    {"set":"cn","group":"domestic"},
    {"set":"cn-ip","group":"domestic"}
  ],
  "bindings": [
    {"protocol":"trojan","user":"phone-auto","device":"phone","target":"auto"},
    {"protocol":"trojan","user":"phone-gateway","device":"phone","target":"direct"},
    {"protocol":"trojan","user":"phone-sg","device":"phone","target":"sg"}
  ]
}
```

- Bind each protocol and username pair once. Unnamed and unbound accounts follow existing rules. Use `deny` to block new flows. Removing a binding restores previous routing. To revoke credentials, remove the account from authentication settings and restart the gateway. Publishing keeps existing TCP sessions open.
- `local` connects directly from the client. `direct` exits at the gateway. A node ID pins an upstream. Fixed bindings take priority. With `auto`, the gateway uses the first matching group's default. No match, `auto` or `local` falls through to existing listener rules. An unavailable pinned upstream fails closed.
- Both sides match `entries` against domains and subdomains, IPs and CIDRs. The client refreshes GitHub Raw HTTPS `srs` files hourly via auto. For dynamic server-side text rules, use [native subscriptions](./routing).
- Choose `fixed` for the default alone, `select` for manual switching on supported clients or `urltest` for five-minute checks. Transport accepts `standard`, `fakeip`, `tcp` or `fakeip-tcp`. TCP mode rejects UDP 443 for matching destinations. Applications decide whether to retry over TCP. FakeIP requires DNS interception and may miss applications with their own DNS.

## Revisions and diagnostics

```bash
bifrost policy show
bifrost policy validate policy.json
bifrost policy diff policy.json
bifrost policy publish policy.json --revision 0
bifrost policy explain --user phone-auto --host video.example.org
bifrost policy stats
bifrost policy history
bifrost policy rollback 0 --revision 1
```

Save the document field from `show` to edit it. The gateway retains ten snapshots. Publish and rollback require the current revision. On HTTP 409, reload and merge edits. Rollback creates a new revision. Use `bifrost policy put nodes node.json --revision 2` to register one object. Collections include nodes, sets, groups, routes and bindings. Routes use the set name, bindings use protocol and user, and all other collections use ID. Publish a complete document to remove or reorder entries.

`explain` predicts a policy choice before existing rules. `stats` counts decisions, including repeated evaluations and UDP packets, and shows the latest choice per account. Counters reset on publication or restart. They do not measure bytes or successful requests. TLS inspection stays unnecessary.

## Private sing-box subscriptions

Feeds are off by default. Set `BIFROST_POLICY_LISTEN=127.0.0.1:18081` and point `BIFROST_POLICY_FEEDS` to a private JSON file readable only by the service account. Create one entry per device. This template shows the auto account. Add phone-gateway and phone-sg with distinct passwords for the policy above. Keep upstream credentials on the gateway.

```json
[{
 "device":"phone",
 "token":"<random-hex-token>",
 "base":{"inbounds":[{"type":"tun","address":["172.19.0.1/30"],"auto_route":true}]},
 "accounts":{
   "phone-auto":{"type":"trojan","server":"hk.example.org","server_port":8444,"password":"REPLACE","tls":{"enabled":true,"server_name":"hk.example.org","certificate":["REPLACE_WITH_PUBLIC_CA_PEM"]}}
 }
}]
```

Generate a hex token from 32 random bytes. Expose only `GET /profiles/<token>` through an HTTPS reverse proxy with access logging disabled for that path. Keep the admin API, templates and plain HTTP private. Treat links as credentials. Rotating a link invalidates the previous URL. Rotate downloaded credentials separately.

Each authorized Trojan account needs both a device binding and a template entry. Include auto and one identity per required exit. Invalid tokens, missing accounts or invalid profile structure return 404. The compiler replaces outbounds, http_clients and route.final and prepends rules to the base profile. Check all label references and run `sing-box check -c profile.json` with sing-box 1.14 or later before distribution. Clients fetch full profiles on their own refresh schedules.

## Manual TUIC rule sets for startup accounts

Bind a lowercase, hyphenated UUID as `user` with protocol `tuic` and target `auto`. Publish the sets, groups and routes in the policy center. All authorized TUIC auto accounts on this instance share the published route sets. Keep secrets out of these sets. The virtual destination `rules.bifrost.invalid` only exists inside authenticated TUIC streams. It needs no listening socket, separate process or profile listener.

This sing-box 1.14 fragment assumes an existing TUIC outbound tagged `gateway`. Explicitly bind the update client to it to send requests through the authenticated tunnel. Reference the downloaded tag in your route or DNS rules.

```json
{
  "http_clients": [{"tag":"updates","detour":"gateway"}],
  "route": {
    "rule_set": [{
      "type":"remote","tag":"media","format":"source","http_client":"updates",
      "url":"http://rules.bifrost.invalid/v1/rules?client=sing-box&format=source&set=media",
      "update_interval":"15m"
    }]
  }
}
```

The defaults are `client=sing-box` and `format=source` (JSON v3). Choose exactly one selector.

- `set=media` returns a referenced inline set with domains, IPs and CIDRs. Sets containing an external SRS return 422. Load the SRS separately on the client.
- `rule=gateway` collects non-local inline route domains. Use `local` for local groups, `tcp` for tcp and fakeip-tcp, `fakeip` for fakeip and fakeip-tcp, or `ipv4` for tcp. The last three exclude local groups.

Only GET is supported. Invalid parameters or formats return 400. Unauthorized requests and unreferenced sets return 404. A new request sees the latest publication or rollback. Matching ETags return 304. Refresh timing is controlled by the client. Credentials and inbound settings stay on the device.
