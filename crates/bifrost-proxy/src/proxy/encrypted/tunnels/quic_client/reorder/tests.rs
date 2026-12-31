use super::*;
use std::{future::poll_fn, sync::Arc, task::Waker};

fn chunk(offset: u64, data: &'static [u8]) -> Chunk {
    Chunk {
        offset,
        bytes: Bytes::from_static(data),
    }
}

#[test]
fn repairs_gap_before_exposing_bytes_and_preserves_partial_reads() {
    static ONE: Semaphore = Semaphore::const_new(1);
    let mut a = Ahead::reserve(&ONE).unwrap();
    assert!(Ahead::reserve(&ONE).is_none());
    let mut cx = Context::from_waker(Waker::noop());
    let mut offset = 7;
    let mut data = [0; 5];
    let mut buf = ReadBuf::new(&mut data);
    buf.put_slice(b"!");
    let mut chunks = [chunk(12, b"fg"), chunk(10, b"de")].into_iter();
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_| match chunks.next() {
            Some(piece) => Poll::Ready(Ok(Some(piece))),
            None => Poll::Pending,
        })
        .is_pending());
    assert_eq!(buf.filled(), b"!");
    assert_eq!(offset, 7);
    assert!(format!("{a:?}").contains("bytes: 4"));
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_| Poll::Ready(Ok(Some(
            chunk(7, b"abc")
        )))),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(buf.filled(), b"!abcd");
    buf.clear();
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_| panic!()),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(buf.filled(), b"efg");
    assert_eq!((offset, a.queue.bytes), (14, 0));
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_| Poll::Ready(Ok(None))),
        Poll::Ready(Ok(()))
    ));
    drop(a);
    assert!(Ahead::reserve(&ONE).is_some());
}

#[test]
fn fragmented_input_yields_and_never_hides_reset_or_gap() {
    static ONE: Semaphore = Semaphore::const_new(1);
    let mut a = Ahead::reserve(&ONE).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let mut storage = [0; 10];
    let mut buf = ReadBuf::new(&mut storage);
    let mut offset = 0;
    let mut i = 0;
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_| {
            i += 2;
            Poll::Ready(Ok(Some(chunk(i, b"x"))))
        })
        .is_pending());
    assert_eq!(a.queue.chunks.len(), 64);
    assert!(
        matches!(a.poll(&mut cx,&mut offset,&mut buf,|_|Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))), Poll::Ready(Err(e)) if e.kind()==io::ErrorKind::ConnectionReset)
    );
    assert!(
        matches!(a.poll(&mut cx,&mut offset,&mut buf,|_|Poll::Ready(Ok(None))),Poll::Ready(Err(e)) if e.kind()==io::ErrorKind::UnexpectedEof)
    );
    assert!(buf.filled().is_empty());
    for j in 64..MAX_CHUNKS {
        a.queue.push(chunk(2 * j as u64 + 2, b"x")).unwrap();
    }
    assert_eq!(
        a.queue.push(chunk(1, b"a")).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let mut q = Queue {
        bytes: MAX_BYTES - 1,
        ..Default::default()
    };
    q.push(chunk(1, b"x")).unwrap();
    assert_eq!(
        q.push(chunk(2, b"y")).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[tokio::test(start_paused = true)]
async fn soft_limit_pauses_without_blocking_repair() {
    static ONE: Semaphore = Semaphore::const_new(1);
    let mut a = Ahead::reserve(&ONE).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let mut storage = [0; 3];
    let mut buf = ReadBuf::new(&mut storage);
    let mut offset = 0;
    a.queue.bytes = MAX_BYTES / 2 - 1;
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_| Poll::Ready(Ok(Some(
            chunk(2, b"c")
        ))))
        .is_pending());
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_| panic!())
        .is_pending());
    tokio::time::advance(Duration::from_millis(6)).await;
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_| Poll::Ready(Ok(Some(
            chunk(0, b"ab")
        )))),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(buf.filled(), b"abc");
}

async fn read(reader: &mut Reader, recv: &mut RecvStream, out: &mut [u8]) -> usize {
    let mut buf = ReadBuf::new(out);
    poll_fn(|cx| reader.poll_read(recv, cx, &mut buf))
        .await
        .unwrap();
    buf.filled().len()
}

#[tokio::test]
async fn live_stream_keeps_header_offset_across_mode_switch_and_eof() {
    crate::ensure_crypto_provider();
    let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let mut trust = rustls::RootCertStore::empty();
    trust.add(leaf.cert.der().clone()).unwrap();
    let config = quinn::ServerConfig::with_single_cert(
        vec![leaf.cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der()).into(),
    )
    .unwrap();
    let addr = "127.0.0.1:0".parse().unwrap();
    let server = quinn::Endpoint::server(config, addr).unwrap();
    let mut client = quinn::Endpoint::client(addr).unwrap();
    client.set_default_client_config(
        quinn::ClientConfig::with_root_certificates(Arc::new(trust)).unwrap(),
    );
    let dial = client
        .connect(server.local_addr().unwrap(), "localhost")
        .unwrap();
    let (sender, receiver) = tokio::join!(dial, async {
        server.accept().await.unwrap().await.unwrap()
    });
    let sender = sender.unwrap();
    let mut send = sender.open_uni().await.unwrap();
    send.write_all(b"hdr").await.unwrap();
    let mut recv = receiver.accept_uni().await.unwrap();
    let mut reader = Reader::new(true);
    let mut bytes = vec![0; BULK as usize];
    assert_eq!(read(&mut reader, &mut recv, &mut []).await, 0);
    assert_eq!(read(&mut reader, &mut recv, &mut bytes).await, 3);
    assert_eq!(&bytes[..3], b"hdr");
    send.write_all(&vec![4; bytes.len()]).await.unwrap();
    let mut n = 0;
    while n < bytes.len() {
        let count = read(&mut reader, &mut recv, &mut bytes[n..]).await;
        assert_ne!(count, 0);
        n += count;
    }
    assert!(bytes.iter().all(|&x| x == 4));
    assert!(reader
        .poll_read(
            &mut recv,
            &mut Context::from_waker(Waker::noop()),
            &mut ReadBuf::new(&mut bytes)
        )
        .is_pending());
    assert!(reader.ahead.is_some());
    send.write_all(b"more").await.unwrap();
    send.finish().unwrap();
    assert_eq!(read(&mut reader, &mut recv, &mut bytes[..2]).await, 2);
    assert_eq!(read(&mut reader, &mut recv, &mut bytes[2..]).await, 2);
    assert_eq!(&bytes[..4], b"more");
    assert_eq!(reader.offset, BULK + 7);
    for _ in 0..2 {
        assert_eq!(read(&mut reader, &mut recv, &mut bytes).await, 0);
    }
    assert!(reader.ahead.is_none());
}
