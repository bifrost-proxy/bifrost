pub mod cli;
pub mod commands;
pub mod config;
mod entrypoint;
pub mod help;
mod operation;
pub mod parsing;
pub mod process;
pub mod runtime_health;

#[cfg(test)]
mod cli_upgrade_checksum_acceptance;

// The full debug Clap parser can exceed libtest's default thread stack.
// Match the CLI stack budget only for tests that exercise this command tree.
#[cfg(test)]
fn run_with_large_stack(test: fn()) {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub use entrypoint::run_cli_main;
