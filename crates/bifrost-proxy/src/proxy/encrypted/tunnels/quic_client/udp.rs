//! A QUIC connection owns its receive queues. Only this task consumes them,
//! even when native and reliable TUIC associations share the same connection.
use super::super::{packet, Message, HANDSHAKE};
use super::MAX_TUIC_FRAME;
use bytes::Bytes;
use quinn::Connection;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::{sync::mpsc, task::JoinSet, time::timeout};

const QUEUE_SIZE: usize = 32;

#[derive(Default)]
struct Routes {
    last_id: u32,
    sinks: HashMap<u32, (bool, mpsc::Sender<Message>)>,
}

pub(super) struct Association {
    pub(super) id: u32,
    pub(super) replies: mpsc::Receiver<Message>,
    routes: Arc<Mutex<Routes>>,
}

impl Drop for Association {
    fn drop(&mut self) {
        self.routes.lock().unwrap().sinks.remove(&self.id);
    }
}

pub(super) struct Dispatcher {
    routes: Arc<Mutex<Routes>>,
    max_id: u32,
    // Dropping the pool entry also aborts the reader and its stream tasks.
    _reader: JoinSet<()>,
}

impl Dispatcher {
    pub(super) fn new(conn: Connection, hy: bool) -> Self {
        let routes = Arc::default();
        let mut reader = JoinSet::new();
        reader.spawn(receive(conn, hy, Arc::clone(&routes)));
        Self {
            routes,
            max_id: if hy { u32::MAX } else { u16::MAX.into() },
            _reader: reader,
        }
    }

    pub(super) fn register(&self, reliable: bool) -> Option<Association> {
        let mut routes = self.routes.lock().unwrap();
        // Never recycle a wire ID on a live connection. A delayed datagram
        // could otherwise be delivered to an unrelated new association.
        if routes.last_id == self.max_id {
            return None;
        }
        routes.last_id += 1;
        let id = routes.last_id;
        let (tx, replies) = mpsc::channel(QUEUE_SIZE);
        routes.sinks.insert(id, (reliable, tx));
        Some(Association {
            id,
            replies,
            routes: Arc::clone(&self.routes),
        })
    }
}

impl Routes {
    fn dispatch(&mut self, event: packet::Event, reliable: bool) {
        match event {
            packet::Event::Packet(id, message) => {
                if let Some((mode, tx)) = self.sinks.get(&id) {
                    if *mode == reliable {
                        // A stalled downstream must not block the connection.
                        let _ = tx.try_send(message);
                    }
                }
            }
            packet::Event::Close(id) => {
                self.sinks.remove(&id);
            }
            packet::Event::Ignore => {}
        }
    }
}

async fn receive(conn: Connection, hy: bool, routes: Arc<Mutex<Routes>>) {
    let mut fragments = packet::Reassembly::default();
    let mut streams = JoinSet::new();
    loop {
        let (bytes, reliable) = tokio::select! {
            datagram = conn.read_datagram() => {
                let Ok(data) = datagram else { return };
                (data, false)
            }
            // Hysteria's unidirectional streams belong to HTTP/3.
            incoming = conn.accept_uni(), if !hy && streams.len() < 32 => {
                let Ok(mut stream) = incoming else { return };
                streams.spawn(async move {
                    timeout(HANDSHAKE, stream.read_to_end(MAX_TUIC_FRAME)).await
                });
                continue;
            }
            Some(done) = streams.join_next() => {
                let Ok(Ok(Ok(data))) = done else { continue };
                (Bytes::from(data), true)
            }
        };
        if let Ok(event) = fragments.parse(&bytes, hy).await {
            routes.lock().unwrap().dispatch(event, reliable);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadowsocks::relay::socks5::Address;

    fn dispatcher() -> Dispatcher {
        Dispatcher {
            routes: Arc::default(),
            max_id: u16::MAX.into(),
            _reader: JoinSet::new(),
        }
    }

    fn reply(id: u32, marker: u8) -> packet::Event {
        let addr = Address::SocketAddress(([127, 0, 0, 1], 9000).into());
        packet::Event::Packet(id, (addr, vec![marker]))
    }

    #[test]
    fn stalled_cancelled_and_closed_routes_are_isolated() {
        let dispatcher = dispatcher();
        let slow = dispatcher.register(false).unwrap();
        let mut fast = dispatcher.register(true).unwrap();
        {
            let mut routes = dispatcher.routes.lock().unwrap();
            for _ in 0..=QUEUE_SIZE {
                routes.dispatch(reply(slow.id, 1), false);
            }
            routes.dispatch(reply(fast.id, 2), false);
            routes.dispatch(packet::Event::Ignore, false);
        }
        assert_eq!(slow.replies.len(), QUEUE_SIZE);
        let old = slow.id;
        drop(slow);
        let mut routes = dispatcher.routes.lock().unwrap();
        assert!(!routes.sinks.contains_key(&old));
        routes.dispatch(reply(old, 3), false);
        routes.dispatch(reply(fast.id, 4), true);
        routes.dispatch(packet::Event::Close(fast.id), true);
        assert_eq!(fast.replies.try_recv().unwrap().1, [4]);
        assert!(fast.replies.is_closed());
    }

    #[test]
    fn exhausting_ids_does_not_replace_or_reuse_a_route() {
        for max_id in [u16::MAX.into(), u32::MAX] {
            let dispatcher = Dispatcher {
                max_id,
                ..dispatcher()
            };
            let mut first = dispatcher.register(false).unwrap();
            dispatcher.routes.lock().unwrap().last_id = max_id - 1;
            let last = dispatcher.register(true).unwrap();
            assert_eq!(last.id, max_id);
            drop(last);
            assert!(dispatcher.register(false).is_none());
            dispatcher
                .routes
                .lock()
                .unwrap()
                .dispatch(reply(first.id, 7), false);
            assert_eq!(first.replies.try_recv().unwrap().1, [7]);
        }
    }
}
