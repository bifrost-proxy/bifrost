pub mod cli;
pub mod commands;
pub mod config;
mod entrypoint;
pub mod help;
pub mod parsing;
pub mod process;
pub mod runtime_health;

#[cfg(test)]
mod cli_upgrade_checksum_acceptance;

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub use entrypoint::run_cli_main;
