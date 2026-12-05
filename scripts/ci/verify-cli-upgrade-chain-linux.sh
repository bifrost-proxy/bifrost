#!/usr/bin/env bash
# Exercise an installed CLI, then run the second upgrade from that same path.
# Usage: script <v0.0.203 tar.gz> <real v0.0.204 candidate binary> <verified v0.0.205 tar.gz>
# Linux x86_64 GNU. Requires a C compiler for process-local DNS fault injection.
# The supplied candidate is built from the PR with only the workspace version
# changed to 0.0.204. The two release archives are verified separately beforehand.
set -euo pipefail
if [[ $# != 3 || $(uname -s)/$(uname -m) != Linux/x86_64 ]]; then
  echo "usage (Linux x86_64): $0 <v203.tar.gz> <candidate-v204> <v205.tar.gz>" >&2
  exit 2
fi

baseline=$(realpath "$1")
candidate=$(realpath "$2")
official=$(realpath "$3")
root=$(mktemp -d)
finish() {
  local status=$?
  local pid
  for pid in "${mirror_pid:-}" "${proxy_pid:-}"; do
    if [[ -n "$pid" ]]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  if [[ $status != 0 ]]; then
    for log in "$root"/*.log; do
      [[ ! -f "$log" ]] || {
        printf '\n=== %s ===\n' "${log##*/}"
        tail -50 "$log"
      }
    done >&2
  fi
  rm -rf "$root"
  return "$status"
}
trap finish EXIT

triple=x86_64-unknown-linux-gnu
name204=bifrost-v0.0.204-$triple
name205=bifrost-v0.0.205-$triple
mirror_assets="$root/mirror/bifrost-proxy/bifrost/releases/download/v0.0.205"
mkdir -p "$root"/{bin,data,home,local} "$root/package/$name204" "$mirror_assets"
cli="$root/bin/bifrost"
tar -xOzf "$baseline" "bifrost-v0.0.203-$triple/bifrost" >"$cli"
chmod +x "$cli"
printf 'data retained\n' >"$root/data/acceptance-marker"
cp "$candidate" "$root/package/$name204/bifrost"
chmod +x "$root/package/$name204/bifrost"
tar -C "$root/package" -czf "$root/local/$name204.tar.gz" "$name204"
cp "$official" "$mirror_assets/$name205.tar.gz"
tar -xOzf "$official" "$name205/bifrost" >"$root/expected-cli"

# Fresh HOME and data prevent any real install detection, certificate changes,
# tray/browser launch or runtime reload. Version pinning does not replace the
# checksum provider; the network upgrade uses the normal HTTPS implementation.
common=(env -i "PATH=$PATH" "HOME=$root/home" "BIFROST_DATA_DIR=$root/data"
  BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1)
run() { "${common[@]}" "$cli" "$@"; }
want_version() {
  local actual
  actual=$(run --version)
  if [[ "$actual" != "bifrost $1" ]]; then
    printf 'Wanted %s, got %s\n' "$1" "$actual" >&2
    return 1
  fi
}
want_version 0.0.203
run upgrade --local-assets "$root/local" >"$root/hop1.log" 2>&1
want_version 0.0.204
cmp "$candidate" "$cli"
run upgrade --help >/dev/null
echo "PASS hop 1: real 0.0.203 installed the candidate 0.0.204 at the same path"

python3 - "$root/mirror" "$root/mirror-port" >"$root/mirror.log" 2>&1 <<'PY' &
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import sys
handler = partial(SimpleHTTPRequestHandler, directory=sys.argv[1])
with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
    Path(sys.argv[2]).write_text(str(server.server_port))
    server.serve_forever()
PY
mirror_pid=$!
for _ in $(seq 1 100); do
  [[ ! -s "$root/mirror-port" ]] || break
  kill -0 "$mirror_pid"
  sleep 0.05
done
mirror="http://127.0.0.1:$(cat "$root/mirror-port")"
next=("${common[@]}" BIFROST_UPGRADE_TEST_ALLOW_RELEASE_OVERRIDES=1
  BIFROST_UPGRADE_TEST_LATEST_VERSION=0.0.205 BIFROST_DISABLE_XZ_ARCHIVE=1 "BIFROST_GITHUB_MIRROR=$mirror"
  "$cli" upgrade)

# Fail DNS for the checksum origin only, in this process. Keep the ordinary
# mirror reachable and do not touch platform TLS roots or the machine's DNS.
cat >"$root/manifest-dns-unavailable.c" <<'C'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <netdb.h>
#include <string.h>
#include <unistd.h>
int getaddrinfo(const char *host, const char *service,
                const struct addrinfo *hints, struct addrinfo **result) {
    int (*system_getaddrinfo)(const char *, const char *,
                              const struct addrinfo *, struct addrinfo **);
    system_getaddrinfo = dlsym(RTLD_NEXT, "getaddrinfo");
    if (host && strcmp(host, "github.com") == 0) {
        static const char marker[] = "fixture: github.com DNS unavailable\n";
        (void)write(STDERR_FILENO, marker, sizeof(marker) - 1);
        return EAI_AGAIN;
    }
    return system_getaddrinfo(host, service, hints, result);
}
C
cc -Wall -Wextra -Werror -fPIC -shared "$root/manifest-dns-unavailable.c" -ldl -o "$root/dns-outage.so"
curl --noproxy '*' -fsSI "$mirror/bifrost-proxy/bifrost/releases/download/v0.0.205/$name205.tar.gz" >/dev/null
if "${common[@]}" "LD_PRELOAD=$root/dns-outage.so" "${next[@]:${#common[@]}}" >"$root/offline.log" 2>&1; then
  echo "offline upgrade unexpectedly returned success" >&2
  exit 1
fi
grep -Fq 'fixture: github.com DNS unavailable' "$root/offline.log"
grep -qi 'could not fetch official release checksums' "$root/offline.log"
want_version 0.0.204
cmp "$candidate" "$cli"
if grep -q 'GET .*tar\.' "$root/mirror.log"; then
  echo "archive was requested before authorization" >&2
  exit 1
fi
test ! -e "$cli.backup"
echo "PASS outage: no archive request and candidate binary is intact"

"${next[@]}" >"$root/hop2.log" 2>&1
want_version 0.0.205
cmp "$root/expected-cli" "$cli"
test ! -e "$cli.backup"
grep -Eq 'GET .*bifrost-v0\.0\.205-x86_64-unknown-linux-gnu\.tar\.gz HTTP/[0-9.]+" 200' "$root/mirror.log"
grep -Fxq 'data retained' "$root/data/acceptance-marker"
echo "PASS hop 2: same command fetched official checksums, installed mirrored 0.0.205, and retained data"

# Repeat the second hop for a network on which only a forward proxy can
# reach GitHub. The relay passes TLS through; the actual GitHub host must
# still authenticate with the unchanged public trust roots.
cp "$candidate" "$cli"
want_version 0.0.204
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
python3 "$script_dir/fixtures/github-checksum-connect.py" "$root/proxy-port" >"$root/proxy.log" 2>&1 &
proxy_pid=$!
for _ in $(seq 1 100); do
  [[ ! -s "$root/proxy-port" ]] || break
  kill -0 "$proxy_pid"
  sleep 0.05
done
proxy="http://127.0.0.1:$(cat "$root/proxy-port")"
"${common[@]}" "LD_PRELOAD=$root/dns-outage.so" "HTTPS_PROXY=$proxy" NO_PROXY=127.0.0.1 \
  "${next[@]:${#common[@]}}" >"$root/proxy-hop2.log" 2>&1
grep -Fq 'fixture: github.com DNS unavailable' "$root/proxy-hop2.log"
grep -Fxq 'CONNECT github.com:443' "$root/proxy.log"
want_version 0.0.205
cmp "$root/expected-cli" "$cli"
test ! -e "$cli.backup"
grep -Fxq 'data retained' "$root/data/acceptance-marker"
echo "PASS proxy-only: official TLS through CONNECT, verified install, and retained data"
