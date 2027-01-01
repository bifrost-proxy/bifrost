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
        .poll(&mut cx, &mut offset, &mut buf, |_, _| match chunks.next() {
            Some(piece) => Poll::Ready(Ok(Some(piece))),
            None => Poll::Pending,
        })
        .is_pending());
    assert_eq!(buf.filled(), b"!");
    assert_eq!(offset, 7);
    assert!(format!("{a:?}").contains("bytes: 4"));
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_, _| Poll::Ready(Ok(
            Some(chunk(7, b"abc"))
        ))),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(buf.filled(), b"!abcd");
    buf.clear();
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_, _| panic!()),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(buf.filled(), b"efg");
    assert_eq!((offset, a.queue.bytes), (14, 0));
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_, _| Poll::Ready(Ok(None))),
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
        .poll(&mut cx, &mut offset, &mut buf, |_, _| {
            i += 2;
            Poll::Ready(Ok(Some(chunk(i, b"x"))))
        })
        .is_pending());
    assert_eq!(a.queue.chunks.len(), 64);
    assert!(
        matches!(a.poll(&mut cx,&mut offset,&mut buf,|_, _|Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))), Poll::Ready(Err(e)) if e.kind()==io::ErrorKind::ConnectionReset)
    );
    assert!(
        matches!(a.poll(&mut cx,&mut offset,&mut buf,|_, _|Poll::Ready(Ok(None))),Poll::Ready(Err(e)) if e.kind()==io::ErrorKind::UnexpectedEof)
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
    // Near the top tier (>= 7.25 MiB) a single out-of-order chunk triggers a pause.
    a.queue.bytes = MAX_BYTES - 3 * MAX_BYTES / 32;
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_, limit| {
            assert_eq!(limit, 4 * 1024);
            Poll::Ready(Ok(Some(chunk(2, b"c"))))
        })
        .is_pending());
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_, _| panic!())
        .is_pending());
    tokio::time::advance(Duration::from_millis(6)).await;
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_, _| Poll::Ready(Ok(
            Some(chunk(0, b"ab"))
        ))),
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

#[test]
fn tier_boundaries_cover_byte_and_chunk_pressure_monotonically() {
    assert_eq!(tier(0), None);
    assert_eq!(tier(SOFT_BYTES - 1), None);
    assert_eq!(
        tier(SOFT_BYTES),
        Some(Tier {
            chunks: 32,
            bytes: 256 * 1024,
            read_limit: DEFAULT_READ_CHUNK,
        })
    );
    let t2_start = SOFT_BYTES + 3 * MAX_BYTES / 16;
    assert_eq!(tier(t2_start - 1).unwrap().chunks, 32);
    assert_eq!(
        tier(t2_start),
        Some(Tier {
            chunks: 24,
            bytes: 192 * 1024,
            read_limit: DEFAULT_READ_CHUNK,
        })
    );
    let t3_start = SOFT_BYTES + 5 * MAX_BYTES / 16;
    assert_eq!(tier(t3_start - 1).unwrap().chunks, 24);
    assert_eq!(
        tier(t3_start),
        Some(Tier {
            chunks: 12,
            bytes: 96 * 1024,
            read_limit: 16 * 1024,
        })
    );
    let t4_start = MAX_BYTES - 3 * MAX_BYTES / 32;
    assert_eq!(tier(t4_start - 1).unwrap().chunks, 12);
    assert_eq!(
        tier(t4_start),
        Some(Tier {
            chunks: 1,
            bytes: 16 * 1024,
            read_limit: 4 * 1024,
        })
    );

    // Chunk-count pressure engages Tier 1 at 4096 chunks even with tiny payloads.
    let mut q = Queue::default();
    for i in 0..(MAX_CHUNKS / 2) {
        q.push(chunk(2 * i as u64 + 1, b"x")).unwrap();
    }
    assert_eq!(q.bytes, MAX_CHUNKS / 2);
    assert_eq!(q.pressure(), SOFT_BYTES);
    assert_eq!(tier(q.pressure()).unwrap().chunks, 32);
}

#[tokio::test(start_paused = true)]
async fn cross_poll_chunk_budget_persists_across_pending_and_resets_on_repair() {
    static ONE: Semaphore = Semaphore::const_new(1);
    let mut a = Ahead::reserve(&ONE).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let mut storage = [0; 16];
    let mut buf = ReadBuf::new(&mut storage);
    let mut offset = 0u64;
    a.queue.bytes = SOFT_BYTES;

    // First poll delivers 20 out-of-order chunks then returns Pending: no delay yet.
    let mut seq = 100u64;
    let mut delivered = 0usize;
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_, limit| {
            assert_eq!(limit, DEFAULT_READ_CHUNK);
            if delivered < 20 {
                delivered += 1;
                seq += 2;
                Poll::Ready(Ok(Some(chunk(seq, b"a"))))
            } else {
                Poll::Pending
            }
        })
        .is_pending());
    assert_eq!(a.batch_chunks, 20);
    assert!(a.delay.is_none());

    // Second poll delivers 12 more chunks (20 + 12 = 32): arms 5 ms delay and resets counters.
    let mut second = 0usize;
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_, _| {
            if second < 12 {
                second += 1;
                seq += 2;
                Poll::Ready(Ok(Some(chunk(seq, b"b"))))
            } else {
                panic!("must pause once 32-chunk cross-poll budget is exhausted")
            }
        })
        .is_pending());
    assert_eq!((a.batch_chunks, a.batch_bytes), (0, 0));
    assert!(a.delay.is_some());

    // Advance past 5 ms; push 10 more out-of-order chunks then immediately repair offset 0.
    tokio::time::advance(PAUSE + Duration::from_millis(1)).await;
    let mut phase = 0usize;
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_, _| {
            phase += 1;
            if phase <= 10 {
                seq += 2;
                Poll::Ready(Ok(Some(chunk(seq, b"c"))))
            } else {
                Poll::Ready(Ok(Some(chunk(0, b"ok!"))))
            }
        }),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(buf.filled(), b"ok!");
    assert_eq!(offset, 3);
    assert_eq!((a.batch_chunks, a.batch_bytes), (0, 0));
    assert!(a.delay.is_none());
}

#[tokio::test(start_paused = true)]
async fn per_batch_byte_budget_pauses_before_chunk_count_is_reached() {
    static ONE: Semaphore = Semaphore::const_new(1);
    let mut a = Ahead::reserve(&ONE).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let mut storage = [0; 16];
    let mut buf = ReadBuf::new(&mut storage);
    let mut offset = 0u64;
    a.queue.bytes = SOFT_BYTES;

    // Four 64 KiB chunks reach the 256 KiB Tier 1 byte budget in just 4 chunks (< 32).
    let payload = Bytes::from(vec![7u8; 64 * 1024]);
    let mut count = 0usize;
    assert!(a
        .poll(&mut cx, &mut offset, &mut buf, |_, limit| {
            assert_eq!(limit, DEFAULT_READ_CHUNK);
            count += 1;
            if count <= 4 {
                Poll::Ready(Ok(Some(Chunk {
                    offset: (count as u64) * 100_000,
                    bytes: payload.clone(),
                })))
            } else {
                panic!("must pause after hitting 256 KiB byte budget")
            }
        })
        .is_pending());
    assert_eq!(count, 4);
    assert!(a.delay.is_some());
    assert_eq!((a.batch_chunks, a.batch_bytes), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn repair_on_final_poll_iteration_delivers_immediately_and_short_reads_skip_delay() {
    static ONE: Semaphore = Semaphore::const_new(1);
    let mut a = Ahead::reserve(&ONE).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let mut offset = 0u64;
    // Deliver 63 out-of-order chunks then repair on the 64th (last) iteration.
    let mut n = 0usize;
    let mut short = [0u8; 2];
    let mut buf = ReadBuf::new(&mut short);
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf, |_, _| {
            n += 1;
            if n < MAX_POLL_CHUNKS {
                Poll::Ready(Ok(Some(chunk((n as u64) * 10 + 100, b"z"))))
            } else {
                Poll::Ready(Ok(Some(chunk(0, b"hello"))))
            }
        }),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(n, MAX_POLL_CHUNKS);
    assert_eq!(buf.filled(), b"he");
    assert_eq!(offset, 2);

    // Arm a synthetic delay and verify short reads from front still drain with zero wait.
    a.delay = Some(Box::pin(sleep(Duration::from_secs(10))));
    let mut rest = [0u8; 3];
    let mut buf2 = ReadBuf::new(&mut rest);
    assert!(matches!(
        a.poll(&mut cx, &mut offset, &mut buf2, |_, _| panic!()),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(buf2.filled(), b"llo");
    assert_eq!(offset, 5);
    assert!(a.delay.is_none());
}

#[tokio::test]
async fn slot_exhaustion_and_cancellation_release_permits_cleanly() {
    static TWO: Semaphore = Semaphore::const_new(2);
    let a = Ahead::reserve(&TWO).unwrap();
    let b = Ahead::reserve(&TWO).unwrap();
    assert!(Ahead::reserve(&TWO).is_none());
    drop(a);
    let c = Ahead::reserve(&TWO).unwrap();
    assert!(Ahead::reserve(&TWO).is_none());
    drop(b);
    drop(c);
    assert_eq!(TWO.available_permits(), 2);
}
