//! Authenticated DNS over QUIC or HTTP/3. No plaintext retry.
use super::*;
use hyper::{
    body::{Buf, Bytes},
    Request,
};
use quinn::{crypto::rustls::QuicClientConfig, Endpoint};
const MEDIA: &str = "application/dns-message";
const MAX: usize = u16::MAX as usize;
pub(crate) fn direct(addr: SocketAddr, index: u32) -> io::Result<Endpoint> {
    let socket = std::net::UdpSocket::bind(if addr.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    })?;
    routes::pin_udp(&socket, index)?;
    socket.set_nonblocking(true)?;
    Endpoint::new(
        Default::default(),
        None,
        socket,
        Arc::new(quinn::TokioRuntime),
    )
}
pub(crate) async fn query(
    endpoint: Endpoint,
    addr: SocketAddr,
    name: &str,
    ca: Option<&str>,
    path: Option<&str>,
    mut data: Vec<u8>,
) -> io::Result<Vec<u8>> {
    let alpn = if path.is_some() {
        b"h3".to_vec()
    } else {
        b"doq".to_vec()
    };
    let tls = remote::tls_config(vec![alpn], ca)?;
    let config = quinn::ClientConfig::new(Arc::new(
        QuicClientConfig::try_from(tls).map_err(io::Error::other)?,
    ));
    let conn = endpoint
        .connect_with(config, addr, name)
        .map_err(io::Error::other)?
        .await?;
    let result = if let Some(path) = path {
        let authority = if name.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{name}]")
        } else {
            name.to_owned()
        };
        let port = addr.port();
        let authority = if port == 443 {
            authority
        } else {
            format!("{authority}:{port}")
        };
        https(conn.clone(), format!("https://{authority}{path}"), data).await
    } else {
        // RFC 9250 uses the stream for correlation. Restore the caller's ID
        // only after checking the reply's length, FIN and zero wire ID.
        let id = zero_id(&mut data)?;
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&u16::try_from(data.len()).map_err(|_| bad())?.to_be_bytes())
            .await?;
        send.write_all(&data).await?;
        send.finish().map_err(io::Error::other)?;
        let frame = recv.read_to_end(MAX + 2).await.map_err(io::Error::other)?;
        decode(frame, id)
    };
    conn.close(0u32.into(), b"");
    result
}
fn zero_id(data: &mut [u8]) -> io::Result<[u8; 2]> {
    if data.len() < 12 {
        return Err(bad());
    }
    let id = [data[0], data[1]];
    data[..2].fill(0);
    Ok(id)
}
fn decode(mut frame: Vec<u8>, id: [u8; 2]) -> io::Result<Vec<u8>> {
    if frame.len() < 14
        || usize::from(u16::from_be_bytes([frame[0], frame[1]])) != frame.len() - 2
        || frame[2..4] != [0, 0]
    {
        return Err(bad());
    }
    frame.drain(..2);
    frame[..2].copy_from_slice(&id);
    Ok(frame)
}
async fn https(conn: quinn::Connection, uri: String, data: Vec<u8>) -> io::Result<Vec<u8>> {
    let (mut driver, mut client) = h3::client::new(h3_quinn::Connection::new(conn))
        .await
        .map_err(io::Error::other)?;
    let request = async {
        let req = Request::post(uri)
            .header("content-type", MEDIA)
            .header("accept", MEDIA)
            .body(())
            .map_err(io::Error::other)?;
        let mut stream = client.send_request(req).await.map_err(io::Error::other)?;
        stream
            .send_data(Bytes::from(data))
            .await
            .map_err(io::Error::other)?;
        stream.finish().await.map_err(io::Error::other)?;
        let response = stream.recv_response().await.map_err(io::Error::other)?;
        if response.status() != 200
            || !response
                .headers()
                .get("content-type")
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(MEDIA.as_bytes()))
        {
            return Err(bad());
        }
        let mut body = Vec::new();
        while let Some(mut chunk) = stream.recv_data().await.map_err(io::Error::other)? {
            if chunk.remaining() > MAX - body.len() {
                return Err(bad());
            }
            body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
        }
        Ok(body)
    };
    tokio::select! {
        res=request=>res,
        err=std::future::poll_fn(|cx|driver.poll_close(cx))=>Err(io::Error::other(err))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_malformed_doq_frames() {
        assert!(zero_id(&mut [1, 2]).is_err());
        let mut valid = [0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        assert_eq!(zero_id(&mut valid).unwrap(), [0x12, 0x34]);
        assert_eq!(&valid[..2], &[0, 0]);
        for frame in [
            vec![],
            vec![0; 13],
            vec![0; 14],
            vec![0, 12, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert!(decode(frame, [1, 2]).is_err());
        }
    }
}
