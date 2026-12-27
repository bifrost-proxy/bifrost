#!/usr/bin/env bash
#
# Verifies release archive downloads through a private-CA HTTPS mirror and
# checks their bytes against an independently prepared fixture manifest.
# Only the test binary receives the fixture; production has no manifest override.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
TMP_DIR=""
SERVER_PID=""
SERVER_LOG=""

cleanup() {
    if [[ -n "$SERVER_PID" ]]; then
        kill "$SERVER_PID" >/dev/null 2>&1 || true
        wait "$SERVER_PID" >/dev/null 2>&1 || true
    fi
    if [[ -n "$TMP_DIR" && -d "$TMP_DIR" ]]; then
        rm -rf "$TMP_DIR"
    fi
}
trap cleanup EXIT

require_tool() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "missing required tool: $1" >&2
        exit 1
    fi
}

start_https_server() {
    local root="$1"
    local cert="$2"
    local key="$3"
    local port_file="$4"
    local server_log="$5"
    python3 - "$root" "$cert" "$key" "$port_file" >"$server_log" 2>&1 <<'PY' &
import functools
import http.server
import pathlib
import ssl
import sys

root, cert, key, port_file = sys.argv[1:5]
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=root)
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(certfile=cert, keyfile=key)
httpd.socket = context.wrap_socket(httpd.socket, server_side=True)
pathlib.Path(port_file).write_text(str(httpd.server_address[1]))
httpd.serve_forever()
PY
    SERVER_PID=$!
}

require_tool cargo
require_tool python3
require_tool openssl
require_tool tar
require_tool curl

TMP_DIR="$(mktemp -d)"
mkdir -p "$TMP_DIR/source" "$TMP_DIR/mirror"
printf '%s\n' 'harmless archive fixture' > "$TMP_DIR/source/content.txt"
ARCHIVE="bifrost-v0.0.205-x86_64-unknown-linux-gnu.tar.gz"
tar -C "$TMP_DIR/source" -czf "$TMP_DIR/mirror/$ARCHIVE" content.txt
# Keep the checksum out of the mirror's web root.
python3 - "$TMP_DIR/mirror/$ARCHIVE" "$TMP_DIR/fixture-checksums.txt" <<'PY'
import hashlib
import pathlib
import sys

archive, manifest = map(pathlib.Path, sys.argv[1:3])
manifest.write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n")
PY

cat > "$TMP_DIR/openssl.cnf" <<'EOF'
[ req ]
distinguished_name = dn
x509_extensions = v3_ca
prompt = no

[ dn ]
CN = Bifrost Upgrade Test CA

[ v3_ca ]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always,issuer
EOF

cat > "$TMP_DIR/server.cnf" <<'EOF'
[ req ]
distinguished_name = dn
req_extensions = v3_req
prompt = no

[ dn ]
CN = 127.0.0.1

[ v3_req ]
basicConstraints = CA:FALSE
keyUsage = digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = @alt_names

[ alt_names ]
IP.1 = 127.0.0.1
DNS.1 = localhost
EOF

openssl req -x509 -newkey rsa:2048 -days 1 -nodes \
    -keyout "$TMP_DIR/ca.key" \
    -out "$TMP_DIR/ca.pem" \
    -config "$TMP_DIR/openssl.cnf" >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes \
    -keyout "$TMP_DIR/server.key" \
    -out "$TMP_DIR/server.csr" \
    -config "$TMP_DIR/server.cnf" >/dev/null 2>&1
openssl x509 -req -days 1 \
    -in "$TMP_DIR/server.csr" \
    -CA "$TMP_DIR/ca.pem" \
    -CAkey "$TMP_DIR/ca.key" \
    -CAcreateserial \
    -out "$TMP_DIR/server.pem" \
    -extensions v3_req \
    -extfile "$TMP_DIR/server.cnf" >/dev/null 2>&1

PORT_FILE="$TMP_DIR/https-port"
SERVER_LOG="$TMP_DIR/https-server.log"
start_https_server "$TMP_DIR/mirror" "$TMP_DIR/server.pem" "$TMP_DIR/server.key" "$PORT_FILE" "$SERVER_LOG"
for _ in {1..300}; do
    [[ -s "$PORT_FILE" ]] && break
    if [[ -n "$SERVER_PID" ]] && ! kill -0 "$SERVER_PID" 2>/dev/null; then
        break
    fi
    sleep 0.1
done
if [[ ! -s "$PORT_FILE" ]]; then
    echo "HTTPS mirror did not start" >&2
    if [[ -n "$SERVER_PID" ]] && ! kill -0 "$SERVER_PID" 2>/dev/null; then
        echo "HTTPS mirror process exited before becoming ready" >&2
    fi
    cat "$SERVER_LOG" >&2 2>/dev/null || true
    exit 1
fi
MIRROR_URL="https://127.0.0.1:$(cat "$PORT_FILE")"
if ! env NO_PROXY="*" no_proxy="*" curl --cacert "$TMP_DIR/ca.pem" \
    -fsS --connect-timeout 1 --max-time 3 \
    "$MIRROR_URL/" >/dev/null 2>&1; then
    echo "HTTPS mirror bound a port but did not answer requests" >&2
    cat "$SERVER_LOG" >&2 2>/dev/null || true
    exit 1
fi

echo "Test mirror: $MIRROR_URL"
cd "$PROJECT_DIR"
if [[ "${BIFROST_UPGRADE_TLS_USE_NEXTEST:-0}" == "1" ]] && command -v cargo-nextest >/dev/null 2>&1; then
    env -u BIFROST_GITHUB_UNSAFE_SSL -u BIFROST_UPGRADE_UNSAFE_SSL -u BIFROST_UNSAFE_SSL \
        UPGRADE_TLS_FIXTURE_MIRROR="$MIRROR_URL" \
        UPGRADE_TLS_FIXTURE_MANIFEST="$TMP_DIR/fixture-checksums.txt" \
        UPGRADE_TLS_FIXTURE_CA="$TMP_DIR/ca.pem" \
        cargo nextest run --locked --workspace --all-features --run-ignored only \
        -E 'package(bifrost-cli) and test(=commands::upgrade::integrity::tests::mirrored_release_archive_transport_with_independent_trust_fixture)' \
        --no-capture
else
    env -u BIFROST_GITHUB_UNSAFE_SSL -u BIFROST_UPGRADE_UNSAFE_SSL -u BIFROST_UNSAFE_SSL \
        UPGRADE_TLS_FIXTURE_MIRROR="$MIRROR_URL" \
        UPGRADE_TLS_FIXTURE_MANIFEST="$TMP_DIR/fixture-checksums.txt" \
        UPGRADE_TLS_FIXTURE_CA="$TMP_DIR/ca.pem" \
        cargo test --locked -p bifrost-cli --lib \
        commands::upgrade::integrity::tests::mirrored_release_archive_transport_with_independent_trust_fixture \
        -- --exact --ignored --nocapture
fi
