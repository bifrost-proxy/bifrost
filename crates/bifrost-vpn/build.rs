// Official Windows jobs supply an architecture-matched, signed distribution.
// Offline developer builds retain the adjacent DLL fallback.
fn main() {
    println!("cargo:rerun-if-env-changed=BIFROST_WINTUN_DLL");
    println!("cargo:rustc-check-cfg=cfg(embedded_wintun)");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        if let Some(path) = std::env::var_os("BIFROST_WINTUN_DLL") {
            println!(
                "cargo:rerun-if-changed={}",
                std::path::Path::new(&path).display()
            );
            let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
            std::fs::copy(path, out.join("wintun.dll")).expect("copy verified Wintun distribution");
            println!("cargo:rustc-cfg=embedded_wintun");
        }
    }
}
