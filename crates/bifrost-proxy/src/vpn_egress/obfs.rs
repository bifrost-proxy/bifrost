//! Built-in SIP003 simple-obfs HTTP framing for the encrypted TCP stream.
use super::*;
use base64::{engine::general_purpose::URL_SAFE, Engine};
use bytes::{Buf, Bytes};
use std::{
    pin::Pin,
    task::{ready, Context, Poll},
};
use tokio::io::{AsyncBufRead, BufReader, ReadBuf};

pub(super) fn wrap(io: Connection, authority: &str) -> io::Result<Connection> {
    let host = authority
        .parse::<hyper::http::uri::Authority>()
        .map_err(io::Error::other)?;
    let nonce = URL_SAFE.encode(rand::random::<[u8; 16]>());
    let request=format!("GET / HTTP/1.1\r\nHost: {host}\r\nUser-Agent: curl/7.42.0\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {nonce}\r\nContent-Length: ");
    Ok(Box::new(Http {
        socket: BufReader::new(io),
        request: Some(request),
        prefix: Bytes::new(),
        response: Some(Vec::new()),
    }))
}
struct Http {
    socket: BufReader<Connection>,
    request: Option<String>,
    prefix: Bytes,
    response: Option<Vec<u8>>,
}
impl AsyncWrite for Http {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let this = self.get_mut();
        if let Some(request) = this.request.take() {
            this.prefix = Bytes::from(format!("{request}{}\r\n\r\n", data.len()));
        }
        while !this.prefix.is_empty() {
            let n = ready!(Pin::new(&mut this.socket).poll_write(cx, &this.prefix))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            this.prefix.advance(n);
        }
        Pin::new(&mut this.socket).poll_write(cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}
impl AsyncRead for Http {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        while let Some(header) = this.response.as_mut() {
            let data = ready!(Pin::new(&mut this.socket).poll_fill_buf(cx))?;
            if data.is_empty() {
                return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
            }
            let mut consumed = 0;
            for &b in data {
                header.push(b);
                consumed += 1;
                if header.len() > 8192 {
                    return Poll::Ready(Err(io::ErrorKind::InvalidData.into()));
                }
                if header.ends_with(b"\r\n\r\n") {
                    if !header.starts_with(b"HTTP/1.1 101 ") {
                        return Poll::Ready(Err(io::Error::other("simple-obfs upgrade refused")));
                    }
                    this.response = None;
                    break;
                }
            }
            Pin::new(&mut this.socket).consume(consumed);
        }
        Pin::new(&mut this.socket).poll_read(cx, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn preserves_partial_headers_and_following_bytes() {
        let (a, b) = tokio::io::duplex(16);
        let mut io = wrap(Box::new(a), "test.invalid:81").unwrap();
        let client = async {
            io.write_all(b"abc").await.unwrap();
            io.write_all(b"def").await.unwrap();
            io.flush().await.unwrap();
            io.shutdown().await.unwrap();
            let mut body = Vec::new();
            io.read_to_end(&mut body).await.unwrap();
            assert_eq!(body, b"response")
        };
        let server = async {
            let mut reader = BufReader::new(b);
            let mut header = String::new();
            while !header.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut header).await.unwrap(), 0);
            }
            assert!(header.contains("Host: test.invalid:81\r\n"));
            assert!(header.contains("Content-Length: 3\r\n"));
            let mut data = Vec::new();
            reader.read_to_end(&mut data).await.unwrap();
            assert_eq!(data, b"abcdef");
            reader
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\nresponse")
                .await
                .unwrap()
        };
        timeout(Duration::from_secs(3), async {
            tokio::join!(client, server)
        })
        .await
        .unwrap();
        for bad in [
            vec![1; 8193],
            b"HTTP/1.1 403 Forbidden\r\n\r\n".to_vec(),
            vec![],
        ] {
            let (a, mut b) = tokio::io::duplex(16384);
            let mut io = wrap(Box::new(a), "example.org").unwrap();
            b.write_all(&bad).await.unwrap();
            drop(b);
            assert!(io.read_u8().await.is_err());
        }
    }
}
