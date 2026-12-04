use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt;
use hyper::body::{Body, Frame};
use hyper::HeaderMap;

pub enum BoundedBody<B> {
    Complete(Bytes),
    Exceeded(PrefixReplayBody<B>),
}

pub struct PrefixReplayBody<B> {
    prefix: VecDeque<Frame<Bytes>>,
    inner: Pin<Box<B>>,
}

impl<B> PrefixReplayBody<B> {
    pub fn new(prefix: VecDeque<Frame<Bytes>>, inner: B) -> Self {
        Self {
            prefix,
            inner: Box::pin(inner),
        }
    }

    pub fn boxed(self) -> crate::server::BoxBody
    where
        B: Body<Data = Bytes> + Send + Sync + 'static,
        B::Error: Into<crate::server::BodyError>,
    {
        crate::server::box_proxy_body(self)
    }
}

impl<B> Body for PrefixReplayBody<B>
where
    B: Body<Data = Bytes>,
{
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if let Some(frame) = self.prefix.pop_front() {
            return Poll::Ready(Some(Ok(frame)));
        }
        self.inner.as_mut().poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.prefix.is_empty() && self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        let prefix_len = self
            .prefix
            .iter()
            .filter_map(|frame| frame.data_ref())
            .map(|data| data.len() as u64)
            .sum::<u64>();
        let inner = self.inner.size_hint();
        let mut hint = hyper::body::SizeHint::new();
        hint.set_lower(inner.lower().saturating_add(prefix_len));
        if let Some(upper) = inner
            .upper()
            .and_then(|upper| upper.checked_add(prefix_len))
        {
            hint.set_upper(upper);
        }
        hint
    }
}

pub async fn read_body_bounded<B>(mut body: B, max_bytes: usize) -> Result<BoundedBody<B>, B::Error>
where
    B: Body<Data = Bytes> + Unpin,
{
    let mut frames: VecDeque<Frame<Bytes>> = VecDeque::new();
    let mut seen: usize = 0;

    while let Some(frame) = body.frame().await {
        let frame = frame?;
        if let Some(data) = frame.data_ref() {
            seen = seen.saturating_add(data.len());
        }
        frames.push_back(frame);
        if seen > max_bytes {
            return Ok(BoundedBody::Exceeded(PrefixReplayBody::new(frames, body)));
        }
    }

    let mut buf = BytesMut::with_capacity(seen);
    for frame in &frames {
        if let Some(data) = frame.data_ref() {
            buf.extend_from_slice(data);
        }
    }
    Ok(BoundedBody::Complete(buf.freeze()))
}

/// Collect bytes and trailers without dropping frames on overflow. The optional
/// deadline is for interactive capture, never for mandatory response rewriting.
pub async fn read_body_with_trailers_bounded<B>(
    mut body: B,
    max_bytes: usize,
    deadline: Option<tokio::time::Instant>,
) -> Result<(BoundedBody<B>, Option<HeaderMap>), B::Error>
where
    B: Body<Data = Bytes> + Unpin,
{
    let mut frames = VecDeque::new();
    let mut seen = 0usize;
    loop {
        let next = if let Some(deadline) = deadline {
            match tokio::time::timeout_at(deadline, body.frame()).await {
                Ok(next) => next,
                Err(_) => {
                    return Ok((
                        BoundedBody::Exceeded(PrefixReplayBody::new(frames, body)),
                        None,
                    ));
                }
            }
        } else {
            body.frame().await
        };
        let Some(frame) = next else { break };
        let frame = frame?;
        if let Some(data) = frame.data_ref() {
            seen = seen.saturating_add(data.len());
        }
        frames.push_back(frame);
        if seen > max_bytes {
            return Ok((
                BoundedBody::Exceeded(PrefixReplayBody::new(frames, body)),
                None,
            ));
        }
    }
    let mut bytes = bytes::BytesMut::with_capacity(seen);
    let mut trailers = HeaderMap::new();
    for frame in frames {
        match frame.into_data() {
            Ok(data) => bytes.extend_from_slice(&data),
            Err(frame) => {
                if let Ok(fields) = frame.into_trailers() {
                    for (name, value) in fields.iter() {
                        trailers.append(name.clone(), value.clone());
                    }
                }
            }
        }
    }
    let trailers = (!trailers.is_empty()).then_some(trailers);
    Ok((BoundedBody::Complete(bytes.freeze()), trailers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::BodyExt;
    use hyper::body::{Body, Frame, SizeHint};
    use std::collections::VecDeque;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    #[tokio::test]
    async fn generic_replay_preserves_frames_and_the_terminal_error() {
        let body = http_body_util::StreamBody::new(futures_util::stream::iter([
            Ok(Frame::data(Bytes::from_static(b"abc"))),
            Ok(Frame::data(Bytes::from_static(b"def"))),
            Err("fixture stream ended early"),
        ]));
        let BoundedBody::Exceeded(mut replay) = read_body_bounded(body, 2).await.unwrap() else {
            panic!("expected replayable prefix");
        };
        for expected in [b"abc", b"def"] {
            assert_eq!(
                &replay.frame().await.unwrap().unwrap().into_data().unwrap()[..],
                expected
            );
        }
        assert_eq!(
            replay.frame().await.unwrap().unwrap_err(),
            "fixture stream ended early"
        );
    }

    #[derive(Debug)]
    struct TestBody {
        frames: VecDeque<Bytes>,
    }

    impl TestBody {
        fn from_chunks(chunks: &[&[u8]]) -> Self {
            let frames = chunks
                .iter()
                .map(|c| Bytes::copy_from_slice(c))
                .collect::<VecDeque<_>>();
            Self { frames }
        }
    }

    impl Body for TestBody {
        type Data = Bytes;
        type Error = hyper::Error;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
            if let Some(chunk) = self.frames.pop_front() {
                return Poll::Ready(Some(Ok(Frame::data(chunk))));
            }
            Poll::Ready(None)
        }

        fn is_end_stream(&self) -> bool {
            self.frames.is_empty()
        }

        fn size_hint(&self) -> SizeHint {
            SizeHint::default()
        }
    }

    #[tokio::test]
    async fn read_body_bounded_collects_complete_body_when_under_limit() {
        let body = TestBody::from_chunks(&[b"hello", b" ", b"world"]);
        let result = read_body_bounded(body, 1024).await.unwrap();

        match result {
            BoundedBody::Complete(bytes) => {
                assert_eq!(bytes.as_ref(), b"hello world");
            }
            BoundedBody::Exceeded(_) => panic!("expected Complete variant"),
        }
    }

    #[tokio::test]
    async fn read_body_bounded_returns_prefix_replay_when_exceeded() {
        let body = TestBody::from_chunks(&[b"hello", b"world"]);
        let result = read_body_bounded(body, 5).await.unwrap();

        let prefix_body = match result {
            BoundedBody::Exceeded(prefix) => prefix,
            BoundedBody::Complete(_) => panic!("expected Exceeded variant"),
        };

        // PrefixReplayBody should replay the frames we saw before exceeding the limit.
        let mut collected = Vec::new();
        let mut replay = prefix_body;
        while let Some(frame) = replay.frame().await {
            let frame = frame.expect("frame ok");
            if let Some(data) = frame.data_ref() {
                collected.extend_from_slice(data);
            }
        }

        assert_eq!(collected.as_slice(), b"helloworld");
    }

    #[tokio::test]
    async fn prefix_replay_size_hint_includes_only_remaining_prefix_bytes() {
        let prefix = VecDeque::from([
            Frame::data(Bytes::from_static(b"captured")),
            Frame::trailers(hyper::HeaderMap::new()),
        ]);
        let mut body = PrefixReplayBody::new(
            prefix,
            http_body_util::Full::new(Bytes::from_static(b"remaining"))
                .map_err(|never| match never {}),
        );
        assert_eq!(body.size_hint().exact(), Some(17));
        assert_eq!(
            body.frame().await.unwrap().unwrap().data_ref().unwrap(),
            "captured"
        );
        assert_eq!(body.size_hint().exact(), Some(9));
        assert!(body.frame().await.unwrap().unwrap().is_trailers());
        assert_eq!(body.size_hint().exact(), Some(9));
        assert_eq!(body.collect().await.unwrap().to_bytes(), "remaining");

        let unknown = PrefixReplayBody::new(
            VecDeque::from([Frame::data(Bytes::from_static(b"prefix"))]),
            TestBody::from_chunks(&[b"stream"]),
        );
        assert_eq!(unknown.size_hint().lower(), 6);
        assert_eq!(unknown.size_hint().upper(), None);
    }
}
