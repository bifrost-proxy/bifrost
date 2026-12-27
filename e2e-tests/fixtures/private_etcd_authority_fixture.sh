#!/usr/bin/env bash
# Opt-in; run only with local etcd binary and isolated temporary data.
set -euo pipefail
cd "$(dirname "$0")/../.."
for command in etcd openssl curl python3; do command -v "$command" >/dev/null || { echo "missing fixture command: $command" >&2; exit 1; }; done
umask 077
fixture="$(mktemp -d -t bifrost-ha-etcd.XXXXXXXX)"
pid=''
cleanup() { if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi; rm -rf "$fixture"; }
trap cleanup EXIT
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=isolated-ha-test-ca -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' -keyout "$fixture/ca.key" -out "$fixture/ca.crt" >/dev/null 2>&1
openssl req -new -newkey rsa:2048 -nodes -subj /CN=localhost -keyout "$fixture/server.key" -out "$fixture/server.csr" >/dev/null 2>&1
# etcd's JSON gateway self-dials gRPC over TLS using its server certificate.
# The disposable cert must support both purposes; the external client uses
# no CommonName because the gateway rejects ambiguous CN-vs-token auth.
printf 'subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth,clientAuth\nkeyUsage=digitalSignature,keyEncipherment\n' > "$fixture/server.ext"
openssl x509 -req -in "$fixture/server.csr" -CA "$fixture/ca.crt" -CAkey "$fixture/ca.key" -CAcreateserial -days 1 -extfile "$fixture/server.ext" -out "$fixture/server.crt" >/dev/null 2>&1
openssl req -new -newkey rsa:2048 -nodes -subj /O=isolated-fixture-client -keyout "$fixture/client.key" -out "$fixture/client.csr" >/dev/null 2>&1
printf 'extendedKeyUsage=clientAuth\nkeyUsage=digitalSignature\n' > "$fixture/client.ext"
openssl x509 -req -in "$fixture/client.csr" -CA "$fixture/ca.crt" -CAkey "$fixture/ca.key" -CAcreateserial -days 1 -extfile "$fixture/client.ext" -out "$fixture/client.crt" >/dev/null 2>&1
read -r port peer_port < <(python3 - <<'PY'
import socket
sockets=[socket.socket() for _ in range(2)]
for s in sockets: s.bind(('127.0.0.1',0))
print(*(s.getsockname()[1] for s in sockets))
PY
)
url="https://127.0.0.1:$port"
peer="http://127.0.0.1:$peer_port"
etcd --name local-fixture --data-dir "$fixture/data" --listen-client-urls "$url" --advertise-client-urls "$url" --listen-peer-urls "$peer" --initial-advertise-peer-urls "$peer" --initial-cluster "local-fixture=$peer" --initial-cluster-state new --cert-file "$fixture/server.crt" --key-file "$fixture/server.key" --client-cert-auth --trusted-ca-file "$fixture/ca.crt" > "$fixture/etcd.log" 2>&1 &
pid=$!
curl_tls=(curl --noproxy '*' --silent --show-error --fail --max-time 2 --cacert "$fixture/ca.crt" --cert "$fixture/client.crt" --key "$fixture/client.key")
ready=0
for _ in $(seq 1 50); do
    if "${curl_tls[@]}" "$url/health" >/dev/null 2>&1; then ready=1; break; fi
    if ! kill -0 "$pid" 2>/dev/null; then cat "$fixture/etcd.log" >&2; exit 1; fi
    sleep 0.2
done
[[ "$ready" == 1 ]] || { echo "isolated etcd not ready" >&2; exit 1; }
echo "isolated etcd TLS health ready"
# Dedicated disposable root identity used exclusively inside this test.
password="$(openssl rand -hex 24)"
auth_body="$(python3 -c 'import json,sys; print(json.dumps({"name":"root","password":sys.argv[1]}))' "$password")"
"${curl_tls[@]}" -H 'Content-Type: application/json' --data "$auth_body" "$url/v3/auth/user/add" >/dev/null
"${curl_tls[@]}" -H 'Content-Type: application/json' --data '{"name":"root"}' "$url/v3/auth/role/add" >/dev/null
"${curl_tls[@]}" -H 'Content-Type: application/json' --data '{"user":"root","role":"root"}' "$url/v3/auth/user/grant" >/dev/null
"${curl_tls[@]}" -H 'Content-Type: application/json' --data '{}' "$url/v3/auth/enable" >/dev/null
token="$("${curl_tls[@]}" -H 'Content-Type: application/json' --data "$auth_body" "$url/v3/auth/authenticate" | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')"
unset password auth_body
echo "isolated etcd token authentication ready"
cluster_id="$("${curl_tls[@]}" -H "Authorization: $token" -H 'Content-Type: application/json' --data '{}' "$url/v3/maintenance/status" | python3 -c 'import json,sys; print(json.load(sys.stdin)["header"]["cluster_id"])')"
export BIFROST_HA_TEST_CLUSTER_ID="$cluster_id"
export BIFROST_HA_TEST_URL="$url" BIFROST_HA_TEST_CA="$fixture/ca.crt" BIFROST_HA_TEST_CERT="$fixture/client.crt" BIFROST_HA_TEST_KEY="$fixture/client.key" BIFROST_HA_TEST_TOKEN="$token"
printf '%s' "$token" > "$fixture/token"
export BIFROST_HA_TEST_TOKEN_FILE="$fixture/token"
openssl rand -out "$fixture/commitment.key" 32
export BIFROST_HA_TEST_COMMITMENT_KEY_FILE="$fixture/commitment.key"
if [[ "${BIFROST_HA_RUN_TWO_GATEWAYS:-0}" == "1" ]]; then
    python3 e2e-tests/fixtures/private_ha_two_gateways.py
elif [[ "${BIFROST_HA_TEST_USE_NEXTEST:-0}" == "1" ]]; then
    cargo nextest run --locked --workspace --all-features --run-ignored ignored-only -E 'test(real_etcd_loopback_acquire_drain_failover) | test(real_etcd_runtime_gate)'
else
    cargo test --locked -p bifrost-proxy --all-features --lib real_etcd_ -- --ignored --nocapture
fi
unset BIFROST_HA_TEST_TOKEN token
