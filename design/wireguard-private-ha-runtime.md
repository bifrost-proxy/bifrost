# Linux WireGuard private network: optional active/passive authority
Production opt-in only. Private forwarding, DNS replies and WireGuard peer
sessions are fenced by lease epoch, exact snapshot and local generation.
Proxy-only private bridge is explicitly unavailable in HA mode. Mixed
profiles must route private IPs/DNS over WireGuard; ordinary internet can
use existing HY2/TUIC/Trojan/SS outbounds. No claim of transparent client
failover, cross-region testing or full transport HA until tested.

Use existing private network ACL. Set BIFROST_PRIVATE_NETWORK_HA_CONFIG
to JSON with:
{
  "mode":"active_standby",
  "network_id":"00000000-0000-0000-0000-000000000001",
  "gateway_id":"00000000-0000-0000-0000-000000000002",
  "etcd_origin":"https://etcd.example:2379",
  "etcd_cluster_id":"123456789",
  "etcd_ca_file":"/etc/bifrost/ha/ca.crt",
  "etcd_client_cert_file":"/etc/bifrost/ha/client.crt",
  "etcd_client_key_file":"/etc/bifrost/ha/client.key",
  "etcd_auth_token_file":"/etc/bifrost/ha/token",
  "credential_commitment_key_file":"/etc/bifrost/ha/cluster-key",
  "lease_ttl_seconds":20,
  "renewal_interval_seconds":1,
  "request_timeout_ms":500
}

Gateway IDs must differ. Both must use exact replicated durable device
store and ACL, same WireGuard server key, and same independent random 32-byte
commitment key (openssl rand -out cluster-key 32; chmod 600). Never reuse
WireGuard private keys, passwords, or etcd tokens. Private files must be
regular, no symlink/FIFO, no group/world access. HMAC commits managed
credential records without revealing raw secrets or guessable hashes; schema
2 prevents same-revision divergent secret stores from passing exact comparison.

Use trusted existing etcd quorum, mTLS and scoped RBAC. For the JSON gateway, use a client certificate without a subject CommonName plus the scoped authentication token; the etcd server certificate used for its internal gRPC self-dial must allow both TLS server and client authentication. No insecure mode,
redirects, ambient proxy or forced revoke. Etcd token can rotate by replacing
protected file; certificate/key and commitment key changes require coordinated
restart/drain. Snapshot revision and ownership epochs persist in etcd.

Startup: set BIFROST_PRIVATE_NETWORK_HA_SNAPSHOT_EXPORT to an absolute local
path, mode 0600, and BIFROST_PRIVATE_NETWORK_HA_READY_LISTEN to loopback
address:port. GET /ready reports 503 unless exact local snapshot and lease
are currently valid. Initial server starts non-ready and exports canonical
schema2 metadata. Under a separate administrator-only config:
cargo run -p bifrost-proxy --example private_ha_admin -- initialize /path/admin.json /path/snapshot.json
The read command reports committed revision/fingerprint and draining flag,
never credentials. For changes, drain with revision/fingerprint, wait for
natural lease expiry, replicate exact store/ACL and export, publish with same
expected revision/fingerprint and new export. Do not force-revoke/delete
leases or restore stale etcd state while an old gateway may still serve.
The startup export is not automatic live synchronization.

External stable UDP endpoint or explicit client reconnection is required.
Standby receives no WireGuard data, managed clients re-handshake; old
sessions and queued private packets have no authority after epoch or local
generation changes. Kernel-admitted datagrams cannot be retracted. Bootstrap
unmanaged WireGuard peer is not admitted in HA. Private L4 ingress remains
disabled because QUIC asynchronous retransmits/TLS buffered output are not
proved fenced at actual emission.

Real validation required before deployment: disposable persistent etcd,
two Bifrost processes, same snapshot, SIGSTOP active; natural expiration,
standby acquisition, resumed active remains fenced. TCP/UDP allowed/denied,
stale queued response, DNS pending, revision mismatch, duplicate gateway ID
different process incarnation, quorum partition, etcd restart same data dir,
wrong pinned cluster, real client reconnection at distinct URL and then
stable endpoint. No production rollout from compile/fixture alone.
