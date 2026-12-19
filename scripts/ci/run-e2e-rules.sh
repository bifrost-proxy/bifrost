#!/usr/bin/env bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

cd "$ROOT_DIR"
bash scripts/run_all_e2e.sh --ci --skip-shell --skip-runner --skip-ui --skip-build

# The HTTP fixture runner cannot substitute these per-process ports or
# verify the CONNECT, WebSocket, and encrypted UDP handshakes.
case "$(uname -s)" in
  Linux | Darwin)
    python3 -Bu e2e-tests/tests/test_route_continuity.py
    python3 -Bu e2e-tests/tests/test_listener_routing.py
    # The admin TLS origin uses a separate identity and login. On Linux CI
    # exercise a real second source address without exposing an external port.
    if [[ "$(uname -s)" == Linux && "${GITHUB_ACTIONS:-}" == true ]]; then
      python3 -Bu e2e-tests/tests/test_admin_https.py --peer-source auto
    elif [[ "$(uname -s)" == Darwin && -x /opt/homebrew/opt/openssl@3/bin/openssl ]]; then
      PATH="/opt/homebrew/opt/openssl@3/bin:$PATH" python3 -Bu e2e-tests/tests/test_admin_https.py
    else
      python3 -Bu e2e-tests/tests/test_admin_https.py
    fi
    python3 -Bu e2e-tests/tests/test_automatic_proxy_recovery.py
    ;;
esac
