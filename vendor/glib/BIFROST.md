# GTK3 compatibility patch for RUSTSEC-2024-0429

Both Cargo workspaces resolve GTK3 dependencies that require glib 0.18.
The root lockfile includes the tray dependencies across targets. On Linux,
the desktop app uses GTK3 through Tauri and WebKitGTK.

This directory contains the [glib 0.18.5 crate](https://static.crates.io/crates/glib/glib-0.18.5.crate)
with SHA-256 `233daaf6e83ae6a12a52055f568f9d7cf4671dabb78ff9560ab6da230ce00ee5`.
The only source change is the two-line fix from [gtk-rs-core#1343](https://github.com/gtk-rs/gtk-rs-core/pull/1343)
for [RUSTSEC-2024-0429](https://rustsec.org/advisories/RUSTSEC-2024-0429.html).
In `src/variant_iter.rs`, the C function receives a mutable reference to
its output pointer. The package keeps its upstream version and MIT license.
The archive's Cargo VCS metadata is omitted and the license's trailing blank line is trimmed.

With GLib development files and pkg-config installed, run the upstream
iterator tests with optimizations enabled and verify both dependency trees.

```sh
cargo test --release --manifest-path vendor/glib/Cargo.toml --lib variant_iter::tests::test_variant_str_iter
cargo tree --locked --target all -i glib
cargo tree --locked --manifest-path desktop/src-tauri/Cargo.toml --target x86_64-unknown-linux-gnu -i glib
```

The test command generates a standalone lockfile. Keep it out of the application lockfiles.
Remove both Cargo patches, the workspace exclusion and this directory once
both trees resolve a fixed upstream release. Check new glib advisories
manually while using this local copy, since registry scanners can skip path dependencies.
