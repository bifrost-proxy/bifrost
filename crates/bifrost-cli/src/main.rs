#[cfg(windows)]
use bifrost_cli::commands;
use bifrost_cli::run_cli_main;

#[cfg(windows)]
const WINDOWS_CLI_MAIN_STACK_SIZE: usize = 8 * 1024 * 1024;

#[cfg(windows)]
fn main() {
    // The native tray event loop must stay on the Windows process main thread.
    // Normal CLI commands still run on a larger stack worker thread below.
    commands::tray::run_if_tray_process();

    let handle = std::thread::Builder::new()
        .name("bifrost-cli-main".to_string())
        .stack_size(WINDOWS_CLI_MAIN_STACK_SIZE)
        .spawn(run_cli_main)
        .expect("failed to start bifrost cli main thread");

    if let Err(payload) = handle.join() {
        std::panic::resume_unwind(payload);
    }
}

#[cfg(not(windows))]
fn main() {
    run_cli_main();
}
