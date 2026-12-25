# Remote Invoke E2EE Security Hardening (Phase 0 + Phase 1)

## Background & Threat Model

This document specifies the Phase 0 + Phase 1 cryptographic and protocol hardening for Bifrost Remote Invoke (`bifrost-admin`, `bifrost-cli`, and `packages/bifrost-sync-server`), addressing findings **F-01 through F-12** from the Remote Invoke E2EE security audit under the threat model of an **untrusted / compromised Relay** or **missing transport TLS**.

All protocol changes are designed to remain wire-compatible with both `packages/bifrost-sync-server` and the deployed internal `bifrost-server-v4` Relay without breaking existing Relay routes.

---

## E2EE v3 Protocol Specification

Protocol version is bumped to `E2EE_PROTOCOL_VERSION = 3`. Both Caller (`bifrost-cli`) and Target (`bifrost-admin`) share the canonical cryptographic implementation in `bifrost_admin::remote_invoke::types`.

### 1. `open_call` Encryption, KDF, Strict AAD, and Replay Defense (F-01, F-07)

- **Random 96-bit Nonce + Per-Call Salt**:
  - For every `open_call`, Caller generates:
    - a fresh 96-bit (12-byte) CSPRNG `nonce` (`SystemRandom`, non-zero verified);
    - a fresh `caller_call_nonce` (UUID v4, >= 16 bytes, carried in `OpenCallRequest.call_id` and `aad.call_id`);
    - `issued_at_ms` inside the encrypted command plaintext envelope (`OpenCallPlaintextEnvelope`).
  - HKDF-SHA256 `open_call` key derivation:
    - `salt = SHA256("bifrost-e2e-v3-open-call-salt" || nonce_12b || lp(caller_call_nonce))`
    - `info = lp("bifrost-e2e-v3-c2s-cmd") || lp(caller_eph_pub) || lp(client_eph_pub) || lp(client_instance_id) || lp(command_kind) || lp(caller_long_term_fp) || lp(peer_binding_fp)`
  - Every `open_call` uses an independent 256-bit ChaCha20-Poly1305 key AND a fresh random 96-bit nonce, completely eliminating `(key, nonce)` reuse across calls under reusable grants.
- **Target-Constructed AAD (No Blind Trust of `payload.aad`)**:
  - Target rejects `version != 3`, rejects missing `aad`, and rejects all-zero `nonce`.
  - Target extracts only `caller_call_nonce` from `wire_aad.call_id` (validated length 16..=80, printable ASCII) and constructs `expected_aad` from its own authoritative outer context:
    - `version = 3`, `call_id = caller_call_nonce`, `seq = 0`, `direction = CallerToClient`, `frame_type = Some("command")`, `command_kind = Some(outer_command_kind)`, `sender_key_id = Some(self.identity.instance_id)`, all other optional fields `None`.
  - Target asserts `wire_aad == expected_aad` and passes `serde_json::to_vec(&expected_aad)` to AEAD `open_in_place`.
  - Target validates `abs(now_ms - issued_at_ms) <= 300_000` (5 minutes).
- **Target Replay Dedup Cache**:
  - Target maintains a bounded TTL dedup set (`seen_open_calls`, TTL 10 min, max 16,384 entries) tracking:
    - `outer_call_id` (Relay-assigned `call_id`) — blocks Relay `call_id` reuse (F-07);
    - `(grant_id, nonce_b64)` and `(grant_id, caller_call_nonce)` — blocks cross-`call_id` replay of captured encrypted commands (F-01).
  - Entries are recorded only after AEAD authentication succeeds so unauthenticated traffic cannot pollute the cache.

### 2. Per-Call HKDF Subkey Separation, Strong AAD, Strict Ordering & SHA-256 Anti-Truncation (F-07, F-08)

- **Subkey Derivation**:
  - `salt = SHA256("bifrost-e2e-v3-call-salt" || lp(relay_call_id) || lp(caller_call_nonce))`
  - Mixing `caller_call_nonce` alongside `relay_call_id` ensures that even if a malicious Relay assigns the same `relay_call_id` to two calls (e.g. after Target restart), the derived session keys are completely distinct.
  - Distinct HKDF domain labels derive independent 256-bit keys per direction and frame type:
    - `CallerToClientStdin`: `"bifrost-e2e-v3-c2s-stdin"`
    - `ClientToCallerStdout`: `"bifrost-e2e-v3-s2c-stdout"`
    - `ClientToCallerExit`: `"bifrost-e2e-v3-s2c-exit"`
    - `ClientToCallerStreamFrame`: `"bifrost-e2e-v3-s2c-stream"`
- **Mandatory Structured AAD & Counter Nonce**:
  - Zero `Aad::empty()` on any data/stream/exit/stdin frame.
  - Every frame constructs `EnvelopeAad { version: 3, call_id: relay_call_id, seq, direction, frame_type: Some(...) }` locally on the receiver, verifies `payload.aad == Some(expected_aad)`, and ALWAYS verifies `counter_nonce(direction, seq)` regardless of whether `payload.aad` is present.
- **Ordered Delivery & Anti-Truncation**:
  - Target `stdin`: replaces unordered `ReplayWindow` with `InboundSeqBuffer` (`next_expected_seq = 1`, bounded 64-frame reorder buffer, rejecting `seq == 0`, duplicates, regressions, and out-of-window frames; delivering strictly contiguous bytes).
  - Target `stdout`: tracks `emitted_frames` and a rolling SHA-256 over emitted UTF-8 chunk bytes, embedding `total_frames` and `stdout_sha256` inside `exit_encrypted`.
  - Caller `subscribe_call_events`: reorders frames strictly by `seq = 1..=total_frames`, maintains a rolling SHA-256, and fails closed if any frame is missing, duplicated, out-of-range, or if `SHA-256(stdout) != exit_encrypted.stdout_sha256` or `received_frames != total_frames`.

### 3. Elimination of Uplink & Downlink Plaintext Side-Channels (F-02)

- **Uplink**: `build_open_call_command_summary` sets `masked_args_json = None` and restricts `command_preview` strictly to coarse allowlisted operation names (`shell.exec`, `remote.run`, `file.upload_chunk`, `status`, etc.) with zero shell command text, paths, payloads, or arguments. `packages/bifrost-sync-server` also strips `masked_args_json` and collapses `command_preview` to `command_kind` for high-risk command kinds (`file`, `shell.exec`, `computer.use`, `browser.use`), matching `bifrost-server-v4` MR !209 (`commandSummarySanitizer.ts`).
- **Downlink**: Target encrypts every `/stream-frame` payload (`Stdout`, `Stderr`, `Done`, etc.) as a v3 `EncryptedEnvelope` under `ClientToCallerStreamFrame` (`seq = 1..` with `frame_type = "stream_frame"`, terminal `Done` at `seq = 0` with `frame_type = "stream_done"`).
  - Both `bifrost-server-v4` and `bifrost-sync-server` forward `frame_json` as an opaque string without parsing.
  - Caller `subscribe_call_events_streaming` rejects plaintext `StreamFrame` JSON fail-closed and decrypts every `stream_frame` envelope before feeding `CallerStreamState` (which verifies contiguous byte offsets and SHA-256).
  - Target no longer sends plaintext `stdout_digest`/`stderr_digest` on `ClientCallExitRequest`.

### 4. Caller Fail-Closed Decryption (F-04)

- Removed plaintext passthrough in `decrypt_frame_chunk` when `nonce`/`tag` are empty.
- Removed bare `ciphertext` fallback in `subscribe_call_events`.
- Removed unencrypted `exit` fallback (`exit_code`/`stderr` without `exit_encrypted`) in both `subscribe_call_events` and `subscribe_call_events_streaming`: missing `exit_encrypted` always returns an `Err` (preserving actionable stale-grant reconnect messaging via error classification without ever returning a trusted `Ok(CallResult)`).
- On `subscribe_call_events_streaming`, an authenticated `exit_encrypted` verifies `stdout_sha256` against `CallerStreamState`'s rolling SHA-256, and `run_streaming_dispatch` refuses unauthenticated Relay `/status` terminal completions when digest verification is enabled.
- Stream EOF or idle timeout before authenticated `exit_encrypted` fails closed with `Err`.

### 5. End-to-End Authentication & Anti-Downgrade (F-03, F-05)

- **SSH Mode (F-03)**:
  - Caller computes an end-to-end SSH private key signature `SshAuthProof` over:
    `["bifrost-ssh-connect-e2e-v1", device_code, ssh_key_fingerprint, challenge_id, challenge, caller_ephemeral_pub, caller_pubkey, timestamp]`
    plus a context-bound `caller_ephemeral_sig` signed by Caller's Ed25519 PoP key.
  - Carried inside `caller_info` (forwarded verbatim by deployed `bifrost-server-v4` and `bifrost-sync-server`) and top-level fields.
  - Target **no longer trusts `relay_verified`**: it verifies `SshAuthProof` directly using its own local `ssh_key_store` public key, checks `±60s` timestamp freshness and a bounded replay cache, and verifies `caller_ephemeral_sig`.
  - Both peers bind `caller_long_term_fp` AND `ssh_key_fingerprint` into HKDF.
- **PairCode Mode (F-05)**:
  - Removed unsigned downgrade path in `approve_pairing_with_automation`: Target strictly requires non-empty `caller_pubkey` and valid v2 `caller_ephemeral_sig`.
  - `caller_ephemeral_sig` v2 format (`v2:<ts_ms>:<sig_b64>`) signs `["bifrost-remote-ephemeral-v2", "pair_code:<sha256(pair_code)>", caller_long_term_fp, caller_ephemeral_pub, ts_ms]`, preventing cross-session replay and key substitution.
  - Caller CLI displays its 16-hex fingerprint while waiting for approval so the user can verify it out-of-band on the Target UI.
  - Target signs `client_ephemeral_pub` with its Ed25519 identity key (`client_ephemeral_sig`) and sends `(client_long_term_pubkey, client_ephemeral_sig)` in `GrantDecisionRequest` and `SshConnectResultRequest`. `bifrost-sync-server` forwards both fields; Caller verifies Target's signature fail-closed whenever present and pins `client_long_term_fp` in `LocalConnection`.
  - Channel binding compatibility boundary with deployed `bifrost-server-v4`: `bifrost-server-v4` currently omits `client_long_term_pubkey` from `toGrantSummary`, so PairCode HKDF binds `(caller_long_term_fp, client_instance_id)` symmetrically on both peers (and SSH binds `(caller_long_term_fp, client_instance_id, ssh_key_fingerprint)`), while Target reverse signature + pinning activate automatically on `bifrost-sync-server` and upgraded `bifrost-server-v4`.

### 6. Local Grant Authority (F-09)

- Deleted `recover_grant_info_from_call_open`: unknown `grant_id` in `call_open` reloads Target's local `grant_info_store` only and fails closed if still absent.
- Hardened `preserve_existing_grant_runtime_state`: Relay-originated `grant_created` / `fetch_active_grants` can only narrow `expires_at` / `max_calls` / `remaining_calls` and can never extend expiration, upgrade `grant_mode`, escalate scopes/policies, or reactivate non-active grants.
- Fixed `delete_grant` to call `remove_grant_info(grant_id)`.

### 7. Transport TLS Policy, Local File Permissions & Sync-Server Hardening (F-06, F-10, F-12)

- Pairing watch SSE (`GET /v5/remote-invoke/pairings/:pairingId/watch`) transmits `watch_token` exclusively via `Authorization: Bearer <watch_token>` header and no longer appends `?watch_token=...` to the URL (F-06, fully compatible with `bifrost-server-v4` MR !209 including `RI_DISALLOW_QUERY_WATCH_TOKEN=1` and `packages/bifrost-sync-server`).
- Non-loopback `http://` Relay URLs are rejected by default in both `bifrost-cli` and `bifrost-admin` across all `RelayClient` operations (loopback `127.0.0.1` / `localhost` / `::1` allowed; explicit opt-in via `--allow-insecure-http` or `BIFROST_ALLOW_INSECURE_HTTP_RELAY=1`).
- `remote-connections.json`, `remote-caller-identity.json`, `remote-jobs.json`, `remote-device.key`, `remote-connections.key`, `remote_invoke_grant_crypto.*`, `remote_invoke_grant_policy.json`, `remote_invoke_grant_info.json`, `remote_invoke_ssh_keys.key`, and `remote_invoke_client.json` use atomic temp-file writes (`write_private_file_atomic`) or race-free no-clobber creation (`create_private_file_if_absent`) with `0o600` Unix permissions.
- `bifrost client` temporary targets reject non-loopback plain HTTP unless opted in via `BIFROST_CLIENT_ALLOW_INSECURE_HTTP=1`.
- `packages/bifrost-sync-server`: `verifyPoP` verifies Ed25519 signature (64-byte length checked) BEFORE calling `markNonce`, nonce GC window is widened to `180s` (matching `bifrost-server-v4` MR !209 `POP_NONCE_MIN_TTL_SECS`), and `/pairings/:id/watch` sets `Cache-Control: no-store` and `Referrer-Policy: no-referrer`.
