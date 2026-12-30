//! One writer owns the TUN. Independent relay tasks send on a stable shard
//! for their lifetime. A busy producer cannot occupy another shard's slots.
use super::*;
use std::{collections::VecDeque, task::Poll};

pub(super) struct Output {
    channels: Vec<mpsc::Sender<Vec<u8>>>,
    next: usize,
}

pub(super) fn channel(workers: usize) -> (Output, impl futures_util::Stream<Item = Vec<u8>>) {
    let count = workers.clamp(1, 8).next_power_of_two();
    let (channels, mut receivers): (Vec<_>, VecDeque<_>) =
        (0..count).map(|_| mpsc::channel(1024 / count)).unzip();
    let stream = stream::poll_fn(move |cx| {
        for _ in 0..receivers.len() {
            let mut rx = receivers.pop_front().unwrap();
            match rx.poll_recv(cx) {
                Poll::Ready(None) => continue,
                Poll::Ready(Some(data)) => {
                    receivers.push_back(rx);
                    return Poll::Ready(Some(data));
                }
                Poll::Pending => receivers.push_back(rx),
            }
        }
        if receivers.is_empty() {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    });
    (Output { channels, next: 0 }, stream)
}
impl Output {
    pub(super) fn assign(&mut self) -> mpsc::Sender<Vec<u8>> {
        let sender = self.channels[self.next].clone();
        self.next = (self.next + 1) % self.channels.len();
        sender
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn saturated_shard_does_not_block_sparse_flow_or_close() {
        let (mut out, mut rx) = channel(2);
        let busy = out.assign();
        let idle = out.assign();
        assert!(out.assign().same_channel(&busy));
        for i in 0..512 {
            busy.try_send(vec![i as u8]).unwrap();
        }
        assert!(busy.try_send(vec![]).is_err());
        idle.try_send(vec![99]).unwrap();
        drop((out, busy, idle));
        assert_eq!(rx.next().await, Some(vec![0]));
        assert_eq!(rx.next().await, Some(vec![99]));
        for i in 1..512 {
            assert_eq!(rx.next().await, Some(vec![i as u8]));
        }
        assert_eq!(rx.next().await, None);
    }
}
