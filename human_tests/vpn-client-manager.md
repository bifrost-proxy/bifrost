# Native VPN manager verification

Run from the worktree with a freshly built debug CLI, Playwright Chromium and an isolated temporary directory. Leave the workstation VPN connected. Never install a service or open a real adapter during these checks.

1. Run `node e2e-tests/tests/test_vpn_manager.cjs`. Verify the real local manager rejects anonymous requests and unsupported imports, persists the selected mode across refresh, reports a closed loopback gateway, and deletes the profile. Check light and dark layouts.
2. Run `BIFROST_BIN="$PWD/target/debug/bifrost" python3 e2e-tests/tests/test_native_vpn.py` against its disposable loopback gateway. Verify private DNS over all four encrypted transports, 15 policy sets per preview, discovery permissions and revocation. The exported studio profile with system enabled must pass the CLI check. Set `BIFROST_VPN_TEST_BIN` to the VPN unit-test binary to verify two clients exchanging UDP, TCP SYN and ICMP before and after permission changes with simulated adapters.
3. Run `bifrost vpn check FILE` on exported gateway-only and combined profiles. Expect successful validation without a connection. Check that the original VPN remains connected.
