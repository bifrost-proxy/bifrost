//! A native hit-test can discover a different application after dispatch.
//! Pause that request on its authenticated socket. The host owns the live
//! approval store. No second execution or input replay is needed.
use super::helper_protocol::HelperRpcResponse;
use crate::config::{AutomationError, Result};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

pub(super) type Check<'a> = dyn Fn(Option<&str>, Option<&str>) -> Result<()> + 'a;

pub(super) fn read_reply(
    stream: TcpStream,
    approve: Option<&Check<'_>>,
) -> Result<HelperRpcResponse> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(AutomationError::ComputerUse(
                "CUA helper closed connection before replying".into(),
            ));
        }
        let response: HelperRpcResponse = serde_json::from_str(line.trim())?;
        if response.ok || response.error.as_deref() != Some("approval_required") {
            return Ok(response);
        }
        let target = response.result.unwrap_or_default();
        let app = super::opt_str(&target, "app").filter(|v| !v.trim().is_empty());
        let bundle = super::opt_str(&target, "bundle_id").filter(|v| !v.trim().is_empty());
        let check = approve
            .filter(|_| app.is_some() || bundle.is_some())
            .ok_or_else(|| {
                AutomationError::PolicyDenied("Unexpected Helper approval request".into())
            })?;
        // An error closes the connection. Only an explicit acknowledgement
        // permits the native operation to continue.
        check(app, bundle)?;
        reader.get_mut().write_all(b"approved\n")?;
    }
}

#[cfg(target_os = "macos")]
pub(super) fn ask_host(
    mut stream: &TcpStream,
    app: Option<&str>,
    bundle: Option<&str>,
    wait_ms: u64,
) -> Result<()> {
    use std::io::Read;
    let mut query = HelperRpcResponse::err("approval_required");
    query.result = Some(serde_json::json!({"app": app, "bundle_id": bundle}));
    stream.set_read_timeout(Some(std::time::Duration::from_millis(
        5_000 + wait_ms.min(60_000),
    )))?;
    writeln!(stream, "{}", serde_json::to_string(&query)?)?;
    let mut ack = [0; 9];
    stream.read_exact(&mut ack)?;
    if &ack != b"approved\n" {
        return Err(AutomationError::PolicyDenied(
            "Host did not approve target".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        for socket in [&client, &server] {
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
        }
        (client, server)
    }

    #[test]
    fn approval_frames_require_a_target_and_an_opted_in_host() {
        for target in [
            serde_json::json!({"app":" "}),
            serde_json::json!({"app":"Editor"}),
        ] {
            let (client, mut server) = pair();
            let mut query = HelperRpcResponse::err("approval_required");
            query.result = Some(target.clone());
            writeln!(server, "{}", serde_json::to_string(&query).unwrap()).unwrap();
            let reject = |_: Option<&str>, _: Option<&str>| panic!("empty target reached policy");
            let check: Option<&Check<'_>> = if target["app"] == " " {
                Some(&reject)
            } else {
                None
            };
            assert!(matches!(
                read_reply(client, check),
                Err(AutomationError::PolicyDenied(_))
            ));
        }
        let (client, server) = pair();
        drop(server);
        assert!(matches!(
            read_reply(client, None),
            Err(AutomationError::ComputerUse(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn helper_rejects_unrecognized_host_acknowledgement() {
        let (helper, mut host) = pair();
        host.write_all(b"rejected\n").unwrap();
        assert!(matches!(
            ask_host(&helper, Some("Editor"), None, 0),
            Err(AutomationError::PolicyDenied(_))
        ));
    }
}
