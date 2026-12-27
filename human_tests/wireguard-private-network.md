# Private WireGuard network acceptance

Use a dedicated Bifrost instance and data directory, a separate UDP listener,
and managed account keys created for this test. Do not connect to an existing
production account. Keep the administrative endpoint private. The following
cases are required before promoting a candidate to a live deployment.

| Case | Procedure and expected result |
| --- | --- |
| WGPN-01 | From a fresh unreserved data directory, export the profile and confirm the existing private-address DIRECT rule is unchanged. Initialize the namespace at startup with an explicit empty grant list; verify the reserved route and deny-all behavior. |
| WGPN-02 | Create independent phone, Mac and ungranted test accounts. Apply a single phone-to-Mac TCP 7455 grant using the revisioned management policy, without restarting an initialized single gateway. Connect two actual WireGuard interfaces, verify their assigned virtual addresses and a loopback-safe TCP echo bound to the Mac virtual IP. A valid TCP exchange passes both directions; a different port or third device fails. |
| WGPN-03 | Apply an explicit UDP test port via the revisioned policy without restarting; verify request/reply; send unsolicited reverse traffic and forged source using the automated packet fixture, verify it reaches no peer. |
| WGPN-04 | During an active authorized connection, disable or rotate the phone account, then verify new traffic stops and old credentials fail. Remove the MAC account and ensure the address cannot be accessed by a later account with a reused IP and different identity. Re-enable with fresh credentials and only approved grants. |
| WGPN-05 | Stop the Mac tunnel, verify the private destination does not fall back to DIRECT or the proxy, reconnect it after changing network, and repeat authorization and ordinary internet traffic checks. |
| WGPN-06 | On iPhone SFI, maintain one system VPN profile and route the private CIDR to the WireGuard endpoint; verify Sill paired over local Wi-Fi first, then connects over cellular to the Mac's private address. Confirm screen/control only works for the paired phone. Ensure no public TCP 7455 or other LAN port has been opened. |
| WGPN-07 | In SG use isolated candidate ports and a dedicated config; verify original service listeners and regular traffic remain unchanged. Exercise disconnect/reconnect, authorization failure, and both private and normal traffic. Rollback by stopping only the candidate. |

The local encrypted-packet test is
`cargo test -p bifrost-proxy private_network -- --nocapture`; the export and
account lifecycle tests are in `bifrost-admin`. They are not substitutes for
OS, phone, public-WAN or SG testing. Record actual results, hardware, configs
(redacted), and commit for every run.

## Mixed profile, DNS, and status (candidate)

- Export one managed HY2/TUIC proxy account plus the WG account actually
  assigned to the same device; the original public route and rule feed must
  be unchanged and only the private CIDR reaches its WG endpoint.
- Verify SFI on iPhone / SFM on macOS / matching sing-box CLI release imports
  the configuration without editing the client. Test a system-level WG
  interface on a Mac accepting Sill TCP7455; a userspace outbound alone is
  not sufficient evidence that macOS applications accept inbound traffic.
- Resolve the allowed device's stable name and unique simple label to its
  private address. Test unknown, duplicate, disabled, and denied names, AAAA
  and malformed requests, public DNS packet capture and no direct fallback.
- Send authenticated empty keepalives, roam the UDP endpoint, replay an old
  encrypted datagram, idle beyond freshness, rotate/revoke a credential and
  re-establish with the new credential. Verify last authenticated RX and
  reconnect counters; unknown handshake RTT must display as unknown.
- Test actual private application connections and normal public routes after
  Wi-Fi/cellular or LAN changes, suspend/resume and gateway restart. Record
  timings and observed failures; no simulated result substitutes for Apple
  client or SG WAN acceptance.

## Actual Sill application and failover acceptance

1. On a test Mac with Sill Remote Access already enabled, confirm its
   native WireGuard interface owns its assigned test virtual IPv4 address.
   Keep the original Internet proxy/VPN and system settings intact. Do not
   expose TCP 7455 on the server's public address.
2. With the phone already paired over local Wi-Fi, refresh a local Sill
   connection so the app learns the new reachable address. Use the one
   mixed SFI profile. Disconnect USB, Wi-Fi and Sill Direct Wireless,
   switch to cellular, verify the private destination and a harmless
   input in the paired Mac session. Repeat with VPN off as a negative
   control; local-nearby playback is not a VPN pass.
3. Confirm a different port or ungranted test account cannot connect;
   check ordinary traffic still follows its preexisting authorized route.
   Sleep/wake, change network and verify reconnect/denial again. Disable
   or remove only temporary profiles and accounts at the end.
4. On two isolated Linux gateway processes with shared persistent etcd,
   verify standby 503, first owner 200, old lease expires naturally during
   suspension and new owner becomes ready. After resuming the old process,
   old connections remain denied; explicitly reconnect the real client
   to the new gateway and validate TCP/UDP ACL. Repeat after policy and
   credential change. Stable external ingress, quorum/failure domains and
   mobile roaming are distinct acceptance requirements, not proven by a
   loopback fixture.
5. In HA mode, reject private proxy-only export/binding. Mixed profiles
   route private CIDR over WireGuard. Record observed limitations, including
   that already queued data in reliable transports cannot be recalled.

The pinned stock sing-box 1.14.11 SS2022 profile initializer has exhibited
an intermittent `bad request salt` startup error. The exact dependency
sing-shadowsocks2 5a07ac6276e6 assigns the request salt after writing the
initial request, while the concurrent read checks the response salt; this
is a plausible client-side race, not yet proven for every occurrence.
The test logs that first-attempt failure and allows exactly one new-client
startup for this specific error. TCP/UDP, ACL, credential and data probes
are not retried. Record first-attempt reliability separately; an eventual
test pass does not establish that this client never encounters the race.
Bifrost's server-side salt-echo regression remains mandatory.

## Live policy and mixed-profile acceptance (new)

Verify on an isolated candidate and test-owned listeners only. Record the
initial revision and policy using both the WebUI and CLI. Verify first activation
of a running unreserved instance is rejected without changing its existing
ordinary flows or status, then initialize the namespace at startup with an
explicit empty grant list. With the private
network disabled, demonstrate that the existing public proxy path is unchanged.
Create two distinct managed private device identities, an explicit directional
grant for a single test service port, and a group with membership but mutual
access disabled. Apply; confirm neither membership nor an empty port list causes
unintended access. Enable, then confirm only the granted direction and port
can establish a new connection. Explicitly enable the group mutual grant for
the test service ports and exercise both directions. Revoke the grant while a
TCP and UDP exchange are active, confirm no further private data is delivered
under the obsolete revision, and confirm the normal internet proxy remains
usable. Disable access with the acknowledged current revision and repeat after process
restart with the original startup seed still set, then after removing that seed.
Verify the saved disabled policy and reserved namespace remain effective,
private connections stay denied, and ordinary traffic remains usable. Concurrent WebUI/CLI updates at the same
revision must produce one success and one conflict, not an implicit overwrite.
Test unsupported HA controls: mutation must be refused and status remain
read-only. These are acceptance requirements, not evidence of a completed run.

For each of Hysteria2, TUIC, Trojan and Shadowsocks, select a distinct proxy
credential and the managed WireGuard identity in one mixed profile. Verify a
stock client can simultaneously use the public egress and private routes.
Use independently running test services on separate device identities and
exercise private IP and DNS both ways, allowed and denied ports, credential
rotation, and reconnection. The loopback official-client fixture is separate
from operating-system acceptance: on the actual test Mac, ensure the service
binds to the private interface; a stock iOS/desktop client must reach it with
the expected policy, while a disabled VPN or unauthorized device cannot.
Do not infer Sill reachability from a userspace proxy fixture alone; test Sill
pairing and actual application connectivity only with the user's authorized
devices, keeping application authentication and host firewall protections.
