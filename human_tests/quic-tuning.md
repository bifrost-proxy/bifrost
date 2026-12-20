# Hysteria 2 and TUIC transport settings

Set `BIFROST_BIN` and `SING_BOX_BIN` to absolute paths to release builds. Use a Python environment with aioquic and h2. Run `python3 e2e-tests/tests/test_quic_tuning.py` from the repository root. The command uses a temporary data directory, local origin and real clients. Check each PASS line and the process exit code.

1. **QUIC-01 · Hysteria 2.** Reject an unknown field, empty patch and invalid thresholds. Keep the client running during a change to Cubic. Verify the old request is now stale (409), TUIC is unchanged and a complete 1 MiB download succeeds before the change, afterwards and after reconnecting.
2. **QUIC-02 · TUIC.** Repeat with NewReno on TUIC. Confirm Hysteria 2 retains its previous settings.
3. **QUIC-03 · Rebind and restart.** Move both UDP listeners without restarting. Check the new ports using fresh clients. Restart the server in the same data directory and confirm both saved policies and byte-for-byte downloads.
