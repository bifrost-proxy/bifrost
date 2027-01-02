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
const SOFT_BYTES: usize = MAX_BYTES / 2;
const CHUNK_WEIGHT: usize = MAX_BYTES / MAX_CHUNKS;
const MAX_POLL_CHUNKS: usize = 64;
const DEFAULT_READ_CHUNK: usize = 64 * 1024;
const PAUSE: Duration = Duration::from_millis(5);
static SLOTS: Semaphore = Semaphore::const_new(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tier {
    chunks: usize,
    bytes: usize,
    read_limit: usize,
}

fn tier(pressure: usize) -> Option<Tier> {
    if pressure < SOFT_BYTES {
        None
    } else if pressure < SOFT_BYTES + 3 * MAX_BYTES / 16 {
        // 4.0 MiB .. 5.5 MiB: drain briskly so Quinn's assembler never nears its 1024-gap cap.
        Some(Tier {
            chunks: 32,
            bytes: 256 * 1024,
            read_limit: DEFAULT_READ_CHUNK,
        })
    } else if pressure < SOFT_BYTES + 5 * MAX_BYTES / 16 {
        // 5.5 MiB .. 6.5 MiB
        Some(Tier {
            chunks: 24,
            bytes: 192 * 1024,
            read_limit: DEFAULT_READ_CHUNK,
        })
    } else if pressure < MAX_BYTES - 3 * MAX_BYTES / 32 {
        // 6.5 MiB .. 7.25 MiB
        Some(Tier {
            chunks: 12,
            bytes: 96 * 1024,
            read_limit: 16 * 1024,
        })
    } else {
        // >= 7.25 MiB: bound each read before the 8 MiB hard limit while still polling repairs.
        Some(Tier {
            chunks: 1,
            bytes: 16 * 1024,
            read_limit: 4 * 1024,
        })
    }
}

#[derive(Debug)]
pub(in crate::proxy::encrypted::tunnels) struct Reader {
    offset: u64,
    eligible: bool,
    ahead: Option<Box<Ahead>>,
}

struct Ahead {
    _slot: SemaphorePermit<'static>,
    queue: Queue,
    delay: Option<Pin<Box<Sleep>>>,
    batch_chunks: usize,
    batch_bytes: usize,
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
    pub(in crate::proxy::encrypted::tunnels) fn new(eligible: bool) -> Self {
        Self {
            offset: 0,
            eligible,
            ahead: None,
        }
    }

    pub(in crate::proxy::encrypted::tunnels) fn poll_read(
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
            .poll(cx, &mut self.offset, buf, |cx, limit| {
                // The future is cancel safe. Quinn registers the reader's waker.
                pin!(recv.read_chunk(limit, false))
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
            batch_chunks: 0,
            batch_bytes: 0,
        })
    }

    fn reset_pacing(&mut self) {
        self.batch_chunks = 0;
        self.batch_bytes = 0;
        self.delay = None;
    }

    fn read_limit(&self) -> usize {
        tier(self.queue.pressure()).map_or(DEFAULT_READ_CHUNK, |t| t.read_limit)
    }

    fn note_out_of_order(&mut self, len: usize) {
        let Some(tier) = tier(self.queue.pressure()) else {
            self.batch_chunks = 0;
            self.batch_bytes = 0;
            return;
        };
        self.batch_chunks += 1;
        self.batch_bytes = self.batch_bytes.saturating_add(len);
        if self.batch_chunks >= tier.chunks || self.batch_bytes >= tier.bytes {
            self.batch_chunks = 0;
            self.batch_bytes = 0;
            self.delay = Some(Box::pin(sleep(PAUSE)));
        }
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
        offset: &mut u64,
        buf: &mut ReadBuf<'_>,
        mut read: impl FnMut(&mut Context<'_>, usize) -> Poll<io::Result<Option<Chunk>>>,
    ) -> Poll<io::Result<()>> {
        // Limit work per poll even when a peer sends very small pieces.
        for _ in 0..MAX_POLL_CHUNKS {
            if self.queue.drain(offset, buf) {
                self.reset_pacing();
                return Poll::Ready(Ok(()));
            }
            if let Some(delay) = &mut self.delay {
                ready!(delay.as_mut().poll(cx));
                self.delay = None;
            }
            let limit = self.read_limit();
            let Some(chunk) = ready!(read(cx, limit))? else {
                return Poll::Ready(if self.queue.chunks.is_empty() {
                    Ok(())
                } else {
                    Err(io::ErrorKind::UnexpectedEof.into())
                });
            };
            if chunk.offset == *offset {
                self.queue.front = chunk.bytes;
                self.reset_pacing();
                if self.queue.drain(offset, buf) {
                    return Poll::Ready(Ok(()));
                }
                continue;
            }
            let len = chunk.bytes.len();
            self.queue.push(chunk)?;
            // Above the soft limit pace draining in bounded batches rather than
            // pausing per chunk, keeping Quinn's assembler below its gap cap
            // while respecting the 8 MiB / 8192-chunk application ceiling.
            self.note_out_of_order(len);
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
    fn pressure(&self) -> usize {
        self.bytes
            .max(self.chunks.len().saturating_mul(CHUNK_WEIGHT))
    }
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
