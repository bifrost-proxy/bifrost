// Compiled only by the isolated native upgrade test. This deliberately does
// not copy Apple system binaries or launch an installed Desktop application.
use std::{
    env, fs,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().expect("fixture mode");
    if mode == "ordinary" {
        // Positive control: an ordinary Desktop-owned child with visible argv.
        thread::sleep(Duration::from_secs(120));
        return Ok(());
    }
    assert_eq!(mode, "parent");
    let bundled_cli = args.next().expect("bundled CLI");
    let pid_file = args.next().expect("PID file");
    let ordinary_path = args.next().expect("ordinary fixture");
    let ordinary = ChildGuard(
        Command::new(ordinary_path)
            .arg("ordinary")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()?,
    );
    let mut mcp = ChildGuard(
        Command::new(bundled_cli)
            .args(["mcp", "--mode", "repl"])
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .spawn()?,
    );
    fs::write(pid_file, format!("{} {}\n", mcp.0.id(), ordinary.0.id()))?;
    let status = mcp.0.wait()?;
    // Reap only the fixture-owned sibling.
    drop(mcp);
    drop(ordinary);
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(15), "expected targeted SIGTERM");
    // Report the child's exit and keep the agent host alive until stdin EOF.
    println!("released");
    let mut byte = [0u8; 1];
    std::io::Read::read_exact(&mut std::io::stdin(), &mut byte).ok();
    Ok(())
}
