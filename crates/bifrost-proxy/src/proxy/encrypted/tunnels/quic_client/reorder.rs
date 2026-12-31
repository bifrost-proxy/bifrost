//! A delayed prefix can exhaust the peer's stream credit while later bytes
//! sit in Quinn. Drain a bounded amount out of order, but expose only a
//! contiguous prefix to TCP. Quinn still checks duplicates and fragmentation.
use bytes::{Buf, Bytes};
use quinn::{Chunk, RecvStream};
use std::{
    collections::BTreeMap,
    future::Future,
    io,
    pin::{pin, Pin},
    task::{ready, Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, ReadBuf},
    sync::{Semaphore, SemaphorePermit},
    time::{sleep, Sleep},
};

const BULK: u64 = 128 * 1024;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_CHUNKS: usize = 8192;
static SLOTS: Semaphore = Semaphore::const_new(16);

#[derive(Debug)]
pub(super) struct Reader {
    offset: u64,
    eligible: bool,
    ahead: Option<Box<Ahead>>,
}

struct Ahead {
    _slot: SemaphorePermit<'static>,
    queue: Queue,
    delay: Option<Pin<Box<Sleep>>>,
}

impl std::fmt::Debug for Ahead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ahead")
            .field("bytes", &self.queue.bytes)
            .field("chunks", &self.queue.chunks.len())
            .finish_non_exhaustive()
    }
}

impl Reader {
    pub(super) fn new(eligible: bool) -> Self {
        Self {
            offset: 0,
            eligible,
            ahead: None,
        }
    }

    pub(super) fn poll_read(
        &mut self,
        recv: &mut RecvStream,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let before = buf.filled().len();
        if self.ahead.is_none() {
            let poll = Pin::new(&mut *recv).poll_read(cx, buf);
            self.offset += (buf.filled().len() - before) as u64;
            if poll.is_ready() || !self.eligible || self.offset < BULK {
                return poll;
            }
            // Unordered mode is irreversible. If no slot is free, keep
            // using Quinn's ordered backpressure and its registered waker.
            let Some(ahead) = Ahead::reserve(&SLOTS) else {
                return poll;
            };
            self.ahead = Some(Box::new(ahead));
        }
        let result = self
            .ahead
            .as_mut()
            .unwrap()
            .poll(cx, &mut self.offset, buf, |cx| {
                // The future is cancel safe. Quinn registers the reader's waker.
                pin!(recv.read_chunk(64 * 1024, false))
                    .poll(cx)
                    .map_err(io::Error::from)
            });
        if result.is_ready() && buf.filled().len() == before {
            self.ahead = None;
            self.eligible = false;
            let _ = recv.stop(0u32.into());
        }
        result
    }
}

impl Ahead {
    fn reserve(slots: &'static Semaphore) -> Option<Self> {
        Some(Self {
            _slot: slots.try_acquire().ok()?,
            queue: Queue::default(),
            delay: None,
        })
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
        offset: &mut u64,
        buf: &mut ReadBuf<'_>,
        mut read: impl FnMut(&mut Context<'_>) -> Poll<io::Result<Option<Chunk>>>,
    ) -> Poll<io::Result<()>> {
        // Limit work per poll even when a peer sends very small pieces.
        for _ in 0..64 {
            if self.queue.drain(offset, buf) {
                return Poll::Ready(Ok(()));
            }
            if let Some(delay) = &mut self.delay {
                ready!(delay.as_mut().poll(cx));
                self.delay = None;
            }
            let Some(chunk) = ready!(read(cx))? else {
                return Poll::Ready(if self.queue.chunks.is_empty() {
                    Ok(())
                } else {
                    Err(io::ErrorKind::UnexpectedEof.into())
                });
            };
            if chunk.offset == *offset {
                self.queue.front = chunk.bytes;
                continue;
            }
            self.queue.push(chunk)?;
            // Above the soft limit let Quinn hold the next flight. Recheck
            // its lowest offset after a short delay so a repair can drain.
            if self.queue.bytes >= MAX_BYTES / 2 || self.queue.chunks.len() >= MAX_CHUNKS / 2 {
                self.delay = Some(Box::pin(sleep(Duration::from_millis(5))));
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[derive(Default)]
struct Queue {
    // At most one contiguous chunk, independent of out-of-order accounting.
    front: Bytes,
    chunks: BTreeMap<u64, Bytes>,
    bytes: usize,
}

impl Queue {
    // Quinn's unordered API deduplicates ranges and only yields unseen bytes.
    fn push(&mut self, chunk: Chunk) -> io::Result<()> {
        if chunk.bytes.len() > MAX_BYTES - self.bytes || self.chunks.len() >= MAX_CHUNKS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "QUIC stream reordering limit exceeded",
            ));
        }
        self.bytes += chunk.bytes.len();
        // Don't pin a full packet allocation for a tiny slice.
        self.chunks
            .insert(chunk.offset, Bytes::copy_from_slice(&chunk.bytes));
        Ok(())
    }

    fn drain(&mut self, offset: &mut u64, buf: &mut ReadBuf<'_>) -> bool {
        let before = buf.filled().len();
        while buf.remaining() != 0 {
            if self.front.is_empty() {
                let Some(entry) = self.chunks.first_entry() else {
                    break;
                };
                if *entry.key() != *offset {
                    break;
                }
                self.front = entry.remove();
                self.bytes -= self.front.len();
            }
            let n = self.front.len().min(buf.remaining());
            buf.put_slice(&self.front[..n]);
            *offset += n as u64;
            self.front.advance(n);
        }
        buf.filled().len() != before
    }
}

#[cfg(test)]
mod tests;
