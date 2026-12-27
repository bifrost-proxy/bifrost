# Concrete etcd authority prerequisite (not deployed HA)

This adds a real etcd v3 JSON-gateway backend adapter for the existing
GatewayAuthority local-fence contract. It does not enable cluster mode in
Bifrost, provision etcd, configure a stable UDP ingress, or wire the fence
into forwarding. Do not label gateway failover complete.

## Protocol and controls

- Official etcd v3.6 [JSON gateway](https://etcd.io/docs/v3.6/dev-guide/api_grpc_gateway/),
  [KV/API linearizability guarantees](https://etcd.io/docs/v3.6/learning/api_guarantees/),
  [transactions and leases](https://etcd.io/docs/v3.6/learning/api/),
  [transport security](https://etcd.io/docs/v3.6/op-guide/security/).
- HTTPS origin only, explicit trusted CA and mTLS client cert/key, required
  scoped etcd auth token (JSON gateway doesn't support TLS CN-only auth),
  bounded deadline and read size, no redirects or inherited proxy, no
  connection pooling. Only fixed transaction and lease-grant operations.
  Production token generation/rotation stays outside this module; expiry
  or failed authentication closes the local lease. Use separate admin and
  gateway credentials. Gateway grants cannot write metadata; admin role
  handles initialization/drain/publish. etcd must have RBAC enabled and
  reject unauthenticated clients. No credential strings logged.
- Per-network prefix includes escaped canonical 32-digit UUID. Durable
  metadata contains revision and SHA-256 of exact canonical snapshot
  payload (device bindings, ACL, identity generations; never private keys).
  Durable epoch counter is not tied to a lease. Active owner key is attached
  to an etcd lease, with gateway ID plus unique random *process incarnation*,
  fencing epoch, committed revision and fingerprint. Same gateway ID after
  process restart cannot renew prior process's lease.
- Read all three keys in one quorum-linearizable transaction. Acquire a lease
  using LeaseGrant, then CAS all three revisions/absence in one transaction
  to update durable epoch and install leased owner. Renew only exact same
  incarnation. New acquisition after expiration advances epoch. If any
  compare/error/response uncertainty fails, no local authority; do not
  delete active key, revoke lease, or blindly retry. Leases expire naturally.
  Renewal may create short-lived unused leases after CAS failure: bound
  controller retry rate, use backoff/jitter and monitor lease capacity.
- Local grant validity is half requested authority TTL, measured from start
  of renewal (conservative for transit/timeouts). GatewayFence invalidates on
  expiry, partition or owner/revision change. Use LinuxBootClock rather
  than suspend-excluding Instant; a clock failure closes authority. Configure
  renewal interval shorter than this local half-TTL; if clock or backend SLA
  cannot guarantee the margin, deny clustered operation. The real stable
  ingress/fence still must stop an expired owner from delivering packets.
- Policy publication is a two-step drain/commit (no immediate revocation
  assertion): atomically set draining, which blocks all further renewals;
  wait until previous active key naturally expires; then CAS replace
  metadata with a new revision, reenable acquisition. A pending drain
  is not an effective policy revision. Existing owner can still send until
  conservative local lease deadline; to contain urgent access, independently
  fence network ingress and stop owner, then wait/publish. A local revocation
  event may additionally close local forwarding earlier, but cannot prove
  cross-gateway revocation until authoritative transition.
- Do not force-revoke leases, delete/overwrite leased owner keys or reset
  epoch/snapshot while a previous gateway might still transmit; administrative
  force revoke/restore can bypass normal TTL protection. Etcd restoration
  procedures must fence every old gateway and maintain nonregressing durable
  epochs before re-opening ingress. Trusted gateway credentials can mutate
  their permitted keys; this code is not a Byzantine security protocol.
  Isolate network prefixes and restrict access to approved gateway processes.

## Integration steps

Apply the separate patch from the repository root. It adds a new submodule,
declares it test-only, and adds direct use of the already locked workspace
ureq dependency. The existing single-mode runtime remains unchanged.

When integrating production, remove test-only module gating only once:
1. A distributed configuration is explicitly enabled; validate canonical
   identity/key/policy snapshot, network ID, controller TLS/RBAC credentials,
   stable endpoint, gateway ID. Construct random process-incarnation
   EtcdAuthority and GatewayFence using LinuxBootClock.
2. Implement authentic snapshot serialization/reload and deterministic
   digest check; use SnapshotAdmin::read with read-only authorization to
   retrieve the current snapshot. Persist admin migrations/generation
   revisions and expose pending drain/committed status.
3. Run renewal and refresh in one supervised blocking-task path with rate
   limit, bounded deadlines, fail-closed handling, truthful readiness.
   No etcd call in per-packet forwarding. Renewed lease is insufficient
   unless current snapshots are installed and all final send checks pass.
4. Bind FenceStamp to real private flow/packet and enforce before final
   nonblocking encrypt/send; old stamp must not survive revision, epoch,
   local lease discontinuity or credential change. Integrate real stable
   ingress fencing so that gateway partition/suspension cannot release
   queued packets after takeover. Avoid background queue/retry outside fence.
5. Use three independent etcd failure domains or managed durable etcd
   consensus service and two independently deployed gateway nodes. Validate
   stable UDP endpoint switches ALL members to single fenced active gateway;
   no cross-gateway registry split. Test lease loss, gateway restart,
   etcd quorum partition/leader change, stable-IP re-handshake, ACL drain/
   revision, wrong credentials and old-key/gateway replay. Duplicate instance
   ID test, gateway/node suspension and long pause, authority clock drift
   and backup restore require dedicated fault testing.
6. Only then enable cluster config mode; reject unsupported or unhealthy
   authority configurations rather than fall back to permissive local mode.
   Simultaneous active regional gateways require separate cross-gateway
   authenticated data path and per-device fenced ownership; not supplied here.

## Test status

Standalone crate reuses locked dependency families and imports the real
GatewayFence module. Offline cargo test passed 19, ignored 1 (real etcd).
Tests: metadata and local fence invariants; simulated linearizable CAS
owner/epoch conflict, duplicate process ID, simultaneous contenders from
same read, lease expiry, drain/publish and stale revision, ambiguous write
no revoke/retry, corrupt state fail closed, adapter+fence revocation, Linux
boot clock, rejection of cleartext and invalid URLs.

The simulator is not an etcd server. The real fixture is a separate ignored
test using real HTTPS+mTLS and a local temporary etcd instance, refusing
non-loopback origins. Run run-local-etcd-fixture.sh in the standalone folder
with etcd, openssl, curl, python3 and cargo available. It creates temporary
certs/data/auth, binds loopback only, waits for actual etcd lease expiration
and exercises drain/new owner without force-revocation; cleanup on exit.
Etcd is not installed in the current environment, so that fixture has not
been run. The script passes shell syntax check. No SG/HK/production or
personal-device operations occurred.

The candidate additionally pins the nonzero etcd cluster ID and verifies
the response-header cluster ID on every API response. Misrouting to a
different authority must fail closed. The actual remote authority and
data-plane integration still need testing.
