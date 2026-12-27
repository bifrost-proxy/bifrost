# Release Phase 2 Speedups

## Background

Release `v0.0.220` (GitHub Actions Run `#52039316204`) was the first full 9-platform release after Phase 1 (PR `#641`). End-to-end wall-clock time fell from roughly 2h12m down to 49m25s (`01:39:48Z` to `02:29:13Z`). Phase 2 targets bringing full 9-platform release wall-clock time comfortably under 30 minutes while keeping release runtime performance, macOS core payload validation, signing, MSI/DMG packaging, tag resume, and Cargo lockfile sync contracts intact.

## Evidence From Run `#52039316204` (`v0.0.220`)

### End-to-End Critical Path Breakdown

| Stage / Job | Runner | Wall Time | Primary Bottleneck Observed in Logs |
| --- | --- | --- | --- |
| `Prepare Release` | `ubuntu-latest` | 0m31s | Cache pruning scanned 1 page (`per_page=100`) with a 6 GiB threshold and deleted 0 entries |
| `Frontends` | `ubuntu-latest` | 2m02s | Serial `pnpm run build` (54s) then `pnpm --dir web run build:desktop` (53s), running `tsc -b` twice |
| `Build (x86_64-pc-windows-msvc)` | `windows-latest` (`windows-2025-vs2026`, 4 vCPU) | 39m41s | `Build (native)` 27m39s (`bifrost-admin` 16m12s, `bifrost-proxy` 14m38s) + `Build desktop bundle` 8m51s (6m19s recompile + 1m46s unused NSIS `makensis`) |
| `Build (aarch64-apple-darwin)` | `macos-15` (3 vCPU) | 39m14s | `Build (native)` 29m50s (63 extra ASR/ML crates + `bifrost-admin` 19m17s) + `Package (Unix)` 1m37s (86s single-thread `xz`) + `Build macOS desktop app bundle` 5m34s |
| `Build (aarch64-pc-windows-msvc)` | `windows-11-arm` (4 vCPU) | 28m54s | `Build (native)` 19m05s + `Build desktop bundle` 6m50s (4m46s recompile + 1m21s unused NSIS `makensis`) |
| `Build (x86_64-apple-darwin)` | `macos-15` (3 vCPU) | 27m15s | `Build (native)` 20m21s + `Package (Unix)` 1m22s (71s single-thread `xz`) + `Build macOS desktop app bundle` 3m44s |
| `Create Release` | `ubuntu-latest` | 3m44s | Uploading 21 assets (~1 GB total) to GitHub Releases |
| `Publish npm Packages` | `ubuntu-latest` | 2m45s | Serial `npm publish` across 9 platform packages with 5s intervals |

### Six Root Causes Identified

1. **Workspace LLVM codegen dominates every release build.** Even on a 100% cold cache, compiling ~500 external crates took only 3m12s–7m30s, whereas compiling our own workspace crates (`bifrost-admin` 382k LOC, `bifrost-cli` 145k LOC, `bifrost-proxy` 82k LOC, `bifrost-automation` 51k LOC) took 16m36s–22m17s on macOS and Windows. Because `Prepare Release` bumps workspace package versions on every release, workspace crates always recompile even when `rust-cache` hits.
2. **Desktop builds recompiled ~85% of CLI dependencies.** Despite sharing `CARGO_TARGET_DIR`, `Build desktop bundle` compiled 358 units (158 exact same crate/version pairs plus 146 version-drifted crates). Three mismatches caused this — `desktop/src-tauri/Cargo.toml` lacked `[profile.release]` (`strip = "symbols"`), `desktop/src-tauri/Cargo.toml` enabled `reqwest` default features (`native-tls` / `openssl-sys`), and `desktop/src-tauri/Cargo.lock` had drifted on 201 shared crates.
3. **Windows desktop packaging built an unused NSIS installer.** `tauri.conf.json` sets `"targets": "all"`, and the Windows release step omitted `--bundles msi`, causing `makensis` to burn 105.7s (`x86_64`) and 80.9s (`aarch64`) producing an `.exe` that was discarded immediately.
4. **Repository Actions cache exceeded the 10 GB quota.** Live cache usage reached 11.9 GB, evicting all five Linux release caches within minutes of `v0.0.220` completing. Duplicate desktop artifacts inflated the four macOS/Windows caches to 749–952 MB each (3.46 GB combined), `CARGO_INCREMENTAL=0` was not explicitly set for the custom macOS `rustup` path, and `prepare` only scanned 100 entries with a 6 GiB threshold.
5. **macOS `Package (Unix)` ran single-threaded `xz` compression.** `tar -cJvf` spent 86.3s on `aarch64-apple-darwin` and 71.2s on `x86_64-apple-darwin` compressing a 160 MB binary on one core after `.tar.gz` finished.
6. **Serial `Frontends` and `Publish npm Packages` added ~3 minutes to the critical path.** `Frontends` ran `tsc -b` twice and built `web/dist` and `web/dist-desktop` sequentially. `Publish npm Packages` ran all 9 platform `npm publish` commands serially with 5s sleeps between each.

## Local Benchmark Matrix (`[profile.release]`)

Measured locally on Apple M5 Pro (`CARGO_TARGET_DIR` warm for external crates, rebuilding `bifrost-automation`, `bifrost-admin`, `bifrost-proxy`, and `bifrost-cli`, with stripped `bifrost` binary size verified after `strip`):

| Variant | Profile Settings (Hot Data Plane `bifrost-proxy`/`bifrost-core`/`bifrost-tls`/`bifrost-storage` Stay `opt-level = 3`) | Wall (4 crates) | User CPU (4 crates) | CPU Delta | Stripped Binary | Size Delta |
| --- | --- | --- | --- | --- | --- | --- |
| Baseline | `lto = false` (`thin-local`), `admin=2`, `cli=2`, `automation=3` | 140.9s | 1398.61s | baseline | 147.28 MB | baseline |
| `ctrl_opt1` | `lto = false` (`thin-local`), `admin/cli/automation = 1` | 127.0s | 1098.90s | -21.4% | 152.69 MB | +5.41 MB |
| `ctrl_optS` | `lto = false` (`thin-local`), `admin/cli/automation = "s"` | 120.6s | 1065.95s | -23.8% | 136.58 MB | -10.70 MB |
| `ctrl_opt2_cgu64` | `lto = false` (`thin-local`), `admin/cli/automation = 2`, `codegen-units = 64` | 147.9s | 1480.59s | +5.9% | 155.79 MB | +8.51 MB |
| `lto_off_ctrl_opt1` | `lto = "off"`, `admin/cli/automation = 1` | 104.6s | 865.06s | -38.1% | 155.60 MB | +8.32 MB |
| `lto_off_ctrl_optS` | `lto = "off"`, `admin/cli/automation = "s"` | 105.3s | 857.44s | -38.7% | 141.57 MB | -5.71 MB |
| **Selected (`lto_off_ctrl_optZ`)** | **`lto = "off"`, `admin/cli/automation = "z"`** | **99.7s** | **756.40s** | **-45.9%** | **124.16 MB** | **-23.12 MB (-15.7%)** |

Key takeaways from the benchmark data are clear. Raising `codegen-units` from 16 to 64 regressed both CPU time and binary size due to duplicated generic monomorphizations across CGUs. Combining `lto = "off"` with `opt-level = "z"` strictly on control-plane crates (`bifrost-admin`, `bifrost-cli`, `bifrost-automation`, and `bifrost-desktop`) delivered the largest CPU reduction (-45.9%) while also shrinking the stripped binary by 23.12 MB (-15.7%) and leaving all proxy data-plane crates and third-party libraries at `opt-level = 3`.

## Implemented Phase 2 Changes

1. **Aligned `[profile.release]` across root and desktop (`Cargo.toml`, `desktop/src-tauri/Cargo.toml`)**
   - Set `lto = "off"` alongside `strip = "symbols"` in both root and desktop `[profile.release]`.
   - Set `opt-level = "z"` for `bifrost-admin`, `bifrost-cli`, `bifrost-automation`, and `bifrost-desktop`, keeping `bifrost-proxy`, `bifrost-core`, `bifrost-tls`, `bifrost-storage`, and all third-party crates at `opt-level = 3`.
2. **Deduplicated Desktop Dependencies and Skipped Unused Windows NSIS (`desktop/src-tauri/Cargo.toml`, `desktop/src-tauri/Cargo.lock`, `Cargo.lock`, `.github/workflows/release.yml`)**
   - Switched desktop `reqwest` to `default-features = false` with the same rustls feature set as CLI, removing `native-tls`, `hyper-tls`, `tokio-native-tls`, and `openssl-sys` from the desktop graph.
   - Aligned shared crate versions between `Cargo.lock` and `desktop/src-tauri/Cargo.lock` (raising shared version match rate to 93.7% and replacing yanked `serde 1.0.229` with `1.0.230`). Local desktop rebuild against a warm CLI `CARGO_TARGET_DIR` dropped from 358 units to ~88 units (20.99s on Apple M5 Pro).
   - Passed `--bundles msi` to Windows `tauri build` in `.github/workflows/release.yml`.
3. **Hardened Release Cache Hygiene (`.github/workflows/release.yml`)**
   - Added `CARGO_INCREMENTAL: "0"` to top-level workflow `env`.
   - Kept `Swatinem/rust-cache@v2` on the single root workspace (`. -> target`) after auditing `rust-cache/src/save.ts` and `cleanup.ts`, where two workspaces pointing to the same `target/` directory would sequentially erase each other's exclusive crates. With aligned profiles and lockfiles, desktop builds reuse CLI dependencies from the restored cache while desktop-only artifacts are pruned before save to keep cache archives compact.
   - Updated `Prepare sherpa-onnx archive` on `aarch64-apple-darwin` to pass `static --stage-link-dir`, matching `ci.yml` so warm `rust-cache` restores never miss `libsherpa-onnx-c-api.a`.
   - Upgraded `prepare` cache pruning to paginate up to 500 entries, raise the deletion cap to 150, and target 4 GiB headroom while strictly protecting `refs/heads/main` and `refs/tags/*`.
4. **Parallelized `Frontends` Without `tsBuildInfoFile` Contention (`web/package.json`, `.github/workflows/release.yml`)**
   - Added `build:vite` and `build:desktop:vite` scripts to `web/package.json` while keeping existing `build` and `build:desktop` scripts unchanged.
   - `Frontends` runs `pnpm exec tsc -b` once and then executes `build:vite` and `build:desktop:vite` concurrently.
5. **Parallel Multi-Threaded Unix Archiving (`.github/workflows/release.yml`)**
   - `Package (Unix)` builds `.tar.gz` and `.tar.xz` concurrently and pipes `.tar.xz` through `xz -T0` when available.
6. **Bounded Concurrency in `Publish npm Packages` (`scripts/npm-publish.mjs`)**
   - Switched `npmPublishOnce` to async `spawn` and published the 9 independent platform packages through a bounded concurrency pool (`NPM_PUBLISH_CONCURRENCY`, default 3), retaining `alreadyPublished` idempotency, E409/E429 retry backoff, and strict ordering that publishes `@bifrost-proxy/bifrost` only after all 9 platform packages succeed.

## Projected End-to-End Release Time

| Stage | `v0.0.220` Actual (Cold Cache) | Phase 2 Projected (Cold Cache) | Phase 2 Projected (Warm Cache) |
| --- | --- | --- | --- |
| `Prepare Release` | 0m31s | ~0m30s | ~0m30s |
| `Frontends` | 2m02s | ~1m05s | ~1m05s |
| Slowest Build (`x86_64-pc-windows-msvc` / `aarch64-apple-darwin`) | 39m41s / 39m14s | ~19m30s / ~18m30s | ~15m00s / ~14m30s |
| `Create Release` | 3m44s | ~3m00s | ~3m00s |
| `Publish npm Packages` | 2m45s | ~1m00s | ~1m00s |
| **Total Wall Clock** | **49m25s** | **~25m05s** | **~20m35s** |
