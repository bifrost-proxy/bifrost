use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use crate::runtime::ProxyRuntime as AdminState;
use bifrost_traffic::{
    BodyRef, BodyStreamWriter, FrameDirection, IncrementalContentDecoder, SharedBodyStore,
    TrafficType,
};
use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, Incoming};
use memchr::memchr;
use tokio::time::Sleep;

use crate::server::{box_proxy_body, BodyError, BoxBody};
mod buffered_response_store;
mod openai_like;
mod socket_summary;
#[cfg(test)]
mod sse_tests;

pub use buffered_response_store::StoredRequestBodies;
use buffered_response_store::{
    finish_body_stream, store_buffered_request_bodies, store_response_body_or_schedule,
    StoredResponseBodies,
};
use openai_like::schedule_openai_like_sse_body_derivation;
use socket_summary::persist_socket_summary;

// Keep hot-path metrics updates coarse-grained so high-throughput relays do
// not burn CPU on bookkeeping.
const BODY_TRAFFIC_FLUSH_BYTES: usize = 1024 * 1024;

fn record_first_downstream_byte(state: &AdminState, record_id: &str) {
    state.update_traffic_by_id(record_id, move |record| {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let first_byte_ms = now_ms.saturating_sub(record.timestamp);
        if let Some(ref mut timing) = record.timing {
            if timing.first_byte_ms.is_none() {
                timing.first_byte_ms = Some(first_byte_ms);
            }
        }
    });
}

fn store_body_sync(
    body_store: &SharedBodyStore,
    record_id: &str,
    kind: &str,
    data: &[u8],
) -> Option<BodyRef> {
    body_store.read().store(record_id, kind, data)
}

fn start_body_stream(
    body_store: &SharedBodyStore,
    record_id: &str,
    kind: &str,
) -> std::io::Result<BodyStreamWriter> {
    body_store.read().start_stream(record_id, kind)
}

struct TeeBodyDropGuard {
    capture_payload: bool,
    admin_state: Option<Arc<AdminState>>,
    record_id: String,
    total_bytes: usize,
    pending_traffic_bytes: usize,
    finished: bool,
    upstream_failed: bool,
    buffer: BytesMut,
    max_body_size: usize,
    content_encoding: Option<String>,
    traffic_type: Option<TrafficType>,
    monitor_connection: bool,
    response_headers_size: usize,
    file_writer: Option<BodyStreamWriter>,
}

impl Drop for TeeBodyDropGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.store_body_and_update_record();
        }
    }
}

impl TeeBodyDropGuard {
    fn flush_pending_traffic(&mut self) {
        if self.pending_traffic_bytes == 0 {
            return;
        }

        if let Some(ref state) = self.admin_state {
            let bytes = self.pending_traffic_bytes as u64;
            if let Some(traffic_type) = self.traffic_type {
                state
                    .metrics_collector
                    .add_bytes_received_by_type(traffic_type, bytes);
            } else {
                state.metrics_collector.add_bytes_received(bytes);
            }
            if self.monitor_connection {
                state.connection_monitor.update_traffic(
                    &self.record_id,
                    FrameDirection::Receive,
                    bytes,
                );
            }
        }

        self.pending_traffic_bytes = 0;
    }

    fn store_body_and_update_record(&mut self) {
        self.flush_pending_traffic();
        if let Some(ref state) = self.admin_state {
            let stored_response_bodies =
                if !self.capture_payload || state.get_super_performance_mode() {
                    StoredResponseBodies::default()
                } else if let Some(writer) = self.file_writer.take() {
                    match finish_body_stream(
                        state.body_store.as_ref(),
                        writer,
                        &self.record_id,
                        "response",
                    ) {
                        Some(body_ref) => StoredResponseBodies {
                            primary: Some(body_ref),
                            content_encoding: self.content_encoding.clone(),
                        },
                        None => StoredResponseBodies::default(),
                    }
                } else if !self.buffer.is_empty() {
                    if let Some(ref body_store) = state.body_store {
                        let max_decompress_output_bytes = state
                            .config_manager
                            .as_ref()
                            .and_then(|cm| cm.try_config())
                            .map(|cfg| cfg.sandbox.limits.max_decompress_output_bytes)
                            .unwrap_or(10 * 1024 * 1024);
                        store_response_body_or_schedule(
                            state.clone(),
                            body_store.clone(),
                            self.record_id.clone(),
                            self.buffer.split().freeze(),
                            self.content_encoding.clone(),
                            max_decompress_output_bytes,
                        )
                    } else {
                        StoredResponseBodies::default()
                    }
                } else {
                    StoredResponseBodies::default()
                };

            let upstream_failed = self.upstream_failed;
            let body_bytes = self.total_bytes;
            let total_bytes = body_bytes + self.response_headers_size;
            state.update_traffic_by_id(&self.record_id, move |record| {
                record.response_size = total_bytes;
                record.download_bytes = body_bytes;
                if upstream_failed && record.error_message.is_none() {
                    record.error_message =
                        Some("Upstream HTTP/3 response ended before completion".into());
                }
                if let Some(ref mut timing) = record.timing {
                    if timing.first_byte_ms.is_none() {
                        timing.first_byte_ms = Some(record.duration_ms);
                    }
                }
                if stored_response_bodies.primary.is_some() {
                    record.response_body_ref = stored_response_bodies.primary.clone();
                    record.set_response_body_content_encoding(
                        stored_response_bodies.content_encoding.as_deref(),
                    );
                }
            });

            if self.monitor_connection {
                let socket_status = state.connection_monitor.close_connection(
                    &self.record_id,
                    None,
                    None,
                    state.frame_store.as_ref(),
                    state.ws_payload_store.as_ref(),
                );

                if let Some(socket_status) = socket_status {
                    let record_id = self.record_id.clone();
                    state.update_traffic_by_id(&record_id, move |record| {
                        record.socket_status = Some(socket_status.clone());
                    });
                }
            }
        }
        self.finished = true;
    }
}

struct TeeBody<B> {
    inner: Pin<Box<B>>,
    guard: TeeBodyDropGuard,
}

const DEFAULT_MAX_BODY_BUFFER_SIZE: usize = 10 * 1024 * 1024;

pub struct TeeBodyCaptureOptions {
    pub max_body_size: Option<usize>,
    pub content_encoding: Option<String>,
    pub traffic_type: Option<TrafficType>,
    pub monitor_connection: bool,
    pub response_headers_size: usize,
}

impl<B> TeeBody<B> {
    pub fn new(
        inner: B,
        admin_state: Option<Arc<AdminState>>,
        record_id: String,
        options: TeeBodyCaptureOptions,
    ) -> Self {
        let capture_payload = !admin_state
            .as_ref()
            .is_some_and(|state| state.metadata_only(&record_id));
        let max_size = options
            .max_body_size
            .unwrap_or(DEFAULT_MAX_BODY_BUFFER_SIZE);
        Self {
            inner: Box::pin(inner),
            guard: TeeBodyDropGuard {
                capture_payload,
                admin_state,
                record_id,
                total_bytes: 0,
                pending_traffic_bytes: 0,
                finished: false,
                upstream_failed: false,
                buffer: if capture_payload {
                    BytesMut::with_capacity(8192)
                } else {
                    BytesMut::new()
                },
                max_body_size: max_size,
                content_encoding: options.content_encoding,
                traffic_type: options.traffic_type,
                monitor_connection: options.monitor_connection,
                response_headers_size: options.response_headers_size,
                file_writer: None,
            },
        }
    }

    pub fn boxed(self) -> BoxBody
    where
        B: Body<Data = Bytes, Error = BodyError> + Send + Sync + 'static,
    {
        BodyExt::boxed(self)
    }
}

impl<B> Body for TeeBody<B>
where
    B: Body<Data = Bytes, Error = BodyError>,
{
    type Data = Bytes;
    type Error = BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.guard.finished {
            return Poll::Ready(None);
        }

        match self.inner.as_mut().poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    let had_body_bytes = self.guard.total_bytes > 0;
                    let len = data.len();
                    self.guard.total_bytes += len;
                    self.guard.pending_traffic_bytes =
                        self.guard.pending_traffic_bytes.saturating_add(len);
                    if !had_body_bytes && len > 0 {
                        if let Some(ref state) = self.guard.admin_state {
                            record_first_downstream_byte(state, &self.guard.record_id);
                        }
                    }

                    if let Some(state) = &self.guard.admin_state {
                        state.usage.progress(&self.guard.record_id, 0, len as u64);
                        if state.get_super_performance_mode() {
                            self.guard.capture_payload = false;
                        }
                    }
                    if !self.guard.capture_payload {
                        if self.guard.pending_traffic_bytes >= BODY_TRAFFIC_FLUSH_BYTES {
                            self.guard.flush_pending_traffic();
                        }
                        return Poll::Ready(Some(Ok(frame)));
                    }
                    let mut new_writer: Option<BodyStreamWriter> = None;
                    if self.guard.file_writer.is_none()
                        && self.guard.buffer.len() + len > self.guard.max_body_size
                    {
                        if let Some(ref state) = self.guard.admin_state {
                            if let Some(ref body_store) = state.body_store {
                                new_writer =
                                    start_body_stream(body_store, &self.guard.record_id, "res")
                                        .ok();
                            }
                        }
                    }

                    if let Some(mut writer) = new_writer {
                        if !self.guard.buffer.is_empty() {
                            let _ = writer.write_chunk(&self.guard.buffer);
                            self.guard.buffer.clear();
                        }
                        let _ = writer.write_chunk(data);
                        self.guard.file_writer = Some(writer);
                    } else if self.guard.file_writer.is_some() {
                        if let Some(writer) = self.guard.file_writer.as_mut() {
                            let _ = writer.write_chunk(data);
                        }
                    } else if self.guard.buffer.len() + len <= self.guard.max_body_size {
                        self.guard.buffer.extend_from_slice(data);
                    } else {
                        self.guard.buffer.clear();
                    }

                    if self.guard.pending_traffic_bytes >= BODY_TRAFFIC_FLUSH_BYTES {
                        self.guard.flush_pending_traffic();
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => {
                self.guard.upstream_failed = matches!(&e, BodyError::Upstream(_));
                self.guard.finished = true;
                self.guard.store_body_and_update_record();
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                self.guard.finished = true;
                self.guard.store_body_and_update_record();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.guard.finished || self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

pub fn create_tee_body_with_store(
    body: impl Body<Data = Bytes, Error = BodyError> + Send + Sync + 'static,
    admin_state: Option<Arc<AdminState>>,
    record_id: String,
    options: TeeBodyCaptureOptions,
) -> BoxBody {
    TeeBody::new(body, admin_state, record_id, options).boxed()
}

struct MetricsBodyDropGuard {
    admin_state: Option<Arc<AdminState>>,
    traffic_type: Option<TrafficType>,
    pending_traffic_bytes: usize,
}

impl MetricsBodyDropGuard {
    fn flush_pending_traffic(&mut self) {
        if self.pending_traffic_bytes == 0 {
            return;
        }

        if let Some(ref state) = self.admin_state {
            let bytes = self.pending_traffic_bytes as u64;
            if let Some(traffic_type) = self.traffic_type {
                state
                    .metrics_collector
                    .add_bytes_received_by_type(traffic_type, bytes);
            } else {
                state.metrics_collector.add_bytes_received(bytes);
            }
        }

        self.pending_traffic_bytes = 0;
    }
}

impl Drop for MetricsBodyDropGuard {
    fn drop(&mut self) {
        self.flush_pending_traffic();
    }
}

struct MetricsBody<B> {
    inner: Pin<Box<B>>,
    guard: MetricsBodyDropGuard,
}

impl<B> MetricsBody<B> {
    fn new(
        inner: B,
        admin_state: Option<Arc<AdminState>>,
        traffic_type: Option<TrafficType>,
    ) -> Self {
        Self {
            inner: Box::pin(inner),
            guard: MetricsBodyDropGuard {
                admin_state,
                traffic_type,
                pending_traffic_bytes: 0,
            },
        }
    }

    fn boxed(self) -> BoxBody
    where
        B: Body<Data = Bytes, Error = BodyError> + Send + Sync + 'static,
    {
        BodyExt::boxed(self)
    }
}

impl<B> Body for MetricsBody<B>
where
    B: Body<Data = Bytes, Error = BodyError>,
{
    type Data = Bytes;
    type Error = BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.inner.as_mut().poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    self.guard.pending_traffic_bytes =
                        self.guard.pending_traffic_bytes.saturating_add(data.len());
                    if self.guard.pending_traffic_bytes >= BODY_TRAFFIC_FLUSH_BYTES {
                        self.guard.flush_pending_traffic();
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => {
                self.guard.flush_pending_traffic();
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                self.guard.flush_pending_traffic();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

pub fn create_metrics_body(
    body: impl Body<Data = Bytes, Error = BodyError> + Send + Sync + 'static,
    admin_state: Option<Arc<AdminState>>,
    traffic_type: Option<TrafficType>,
) -> BoxBody {
    MetricsBody::new(body, admin_state, traffic_type).boxed()
}

#[derive(Clone)]
pub struct BodyCaptureHandle {
    state: Arc<Mutex<BodyCaptureState>>,
    admin_state: Option<Arc<AdminState>>,
    record_id: String,
}

struct BodyCaptureState {
    observed: usize,
    body_ref: Option<BodyRef>,
    content_encoding: Option<String>,
    completed: bool,
}

impl BodyCaptureHandle {
    pub fn take(&self) -> Option<BodyRef> {
        self.state.lock().ok()?.body_ref.take()
    }

    pub fn clone_ref(&self) -> Option<BodyRef> {
        self.state.lock().ok()?.body_ref.clone()
    }

    pub fn apply_to(&self, record: &mut bifrost_traffic::TrafficRecord) {
        if let Ok(state) = self.state.lock() {
            if state.observed > 0 {
                record.upload_bytes = state.observed;
            }
            if let Some(body_ref) = state.body_ref.clone() {
                record.request_body_ref = Some(body_ref);
                record.set_request_body_content_encoding(state.content_encoding.as_deref());
            }
        }
    }

    pub fn set_content_encoding(&self, content_encoding: Option<String>) {
        if let Ok(mut capture) = self.state.lock() {
            capture.content_encoding = content_encoding;
            if capture.completed {
                if let Some(ref state) = self.admin_state {
                    let content_encoding = capture.content_encoding.clone();
                    state.update_traffic_by_id(&self.record_id, move |record| {
                        if record.request_body_ref.is_some() {
                            record.set_request_body_content_encoding(content_encoding.as_deref());
                        }
                    });
                }
            }
        }
    }
}

struct RequestTeeBodyDropGuard {
    metadata_only: bool,
    bytes: usize,
    admin_state: Option<Arc<AdminState>>,
    record_id: String,
    file_writer: Option<BodyStreamWriter>,
    capture: BodyCaptureHandle,
}

impl Drop for RequestTeeBodyDropGuard {
    fn drop(&mut self) {
        if self.metadata_only {
            let bytes = self.bytes;
            if let Ok(mut capture) = self.capture.state.lock() {
                capture.observed = bytes;
                capture.completed = true;
            }
            if let Some(state) = &self.admin_state {
                state.update_traffic_by_id(&self.record_id, move |r| r.upload_bytes = bytes);
            }
            return;
        }

        if let Some(writer) = self.file_writer.take() {
            let body_ref = finish_body_stream(
                self.admin_state
                    .as_ref()
                    .and_then(|state| state.body_store.as_ref()),
                writer,
                &self.record_id,
                "request",
            );
            if let Ok(mut capture) = self.capture.state.lock() {
                capture.body_ref = body_ref;
                capture.completed = true;
                if let Some(ref state) = self.admin_state {
                    let body_ref = capture.body_ref.clone();
                    let content_encoding = capture.content_encoding.clone();
                    state.update_traffic_by_id(&self.record_id, move |record| {
                        if let Some(body_ref) = body_ref.clone() {
                            record.request_body_ref = Some(body_ref);
                            record.set_request_body_content_encoding(content_encoding.as_deref());
                        }
                    });
                }
            }
        }
    }
}

pub struct RequestTeeBody {
    inner: Pin<Box<dyn Body<Data = Bytes, Error = BodyError> + Send + Sync>>,
    guard: RequestTeeBodyDropGuard,
}

impl Body for RequestTeeBody {
    type Data = Bytes;
    type Error = BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.inner.as_mut().poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    self.guard.bytes += data.len();
                    if self
                        .guard
                        .admin_state
                        .as_ref()
                        .is_some_and(|s| s.get_super_performance_mode())
                    {
                        self.guard.metadata_only = true;
                    }
                    if self.guard.metadata_only {
                        return Poll::Ready(Some(Ok(frame)));
                    }
                    if self.guard.file_writer.is_none() {
                        let mut new_writer: Option<BodyStreamWriter> = None;
                        if let Some(ref state) = self.guard.admin_state {
                            if let Some(ref body_store) = state.body_store {
                                new_writer =
                                    start_body_stream(body_store, &self.guard.record_id, "req")
                                        .ok();
                            }
                        }
                        if let Some(writer) = new_writer {
                            self.guard.file_writer = Some(writer);
                        }
                    }
                    if let Some(writer) = self.guard.file_writer.as_mut() {
                        let _ = writer.write_chunk(data);
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(e))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

pub fn create_request_tee_body<B>(
    body: B,
    admin_state: Option<Arc<AdminState>>,
    record_id: String,
    content_encoding: Option<String>,
) -> (BoxBody, BodyCaptureHandle)
where
    B: Body<Data = Bytes> + Send + Sync + 'static,
    B::Error: Into<BodyError>,
{
    let body = box_proxy_body(body);
    let capture = BodyCaptureHandle {
        state: Arc::new(Mutex::new(BodyCaptureState {
            observed: 0,
            body_ref: None,
            content_encoding,
            completed: false,
        })),
        admin_state: admin_state.clone(),
        record_id: record_id.clone(),
    };
    let guard = RequestTeeBodyDropGuard {
        metadata_only: admin_state
            .as_ref()
            .is_some_and(|state| state.metadata_only(&record_id)),
        bytes: 0,
        admin_state,
        record_id,
        file_writer: None,
        capture: capture.clone(),
    };
    let body = RequestTeeBody {
        inner: Box::pin(body),
        guard,
    };
    (BodyExt::boxed(body), capture)
}

struct SseTeeBodyDropGuard {
    admin_state: Option<Arc<AdminState>>,
    record_id: String,
    total_bytes: usize,
    finished: bool,
    traffic_type: Option<TrafficType>,
    file_writer: Option<BodyStreamWriter>,
    content_encoding: Option<String>,
    observation_partial: bool,
}

impl Drop for SseTeeBodyDropGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.store_body_and_update_record();
        }
    }
}

impl SseTeeBodyDropGuard {
    fn store_body_and_update_record(&mut self) {
        if let Some(ref state) = self.admin_state {
            let response_body_ref = self.file_writer.take().and_then(|writer| {
                finish_body_stream(
                    state.body_store.as_ref(),
                    writer,
                    &self.record_id,
                    "SSE response",
                )
            });
            schedule_openai_like_sse_body_derivation(
                state.clone(),
                self.record_id.clone(),
                response_body_ref.clone(),
                self.content_encoding.clone(),
            );
            let had_body_bytes = self.total_bytes > 0;
            let content_encoding = self.content_encoding.clone();
            let observation_partial = self.observation_partial;
            state.sse_hub.set_closed(&self.record_id);
            state.update_traffic_by_id(&self.record_id, move |record| {
                let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
                let total_ms = now_ms.saturating_sub(record.timestamp);
                record.duration_ms = record.duration_ms.max(total_ms);
                if let Some(ref mut timing) = record.timing {
                    if timing.first_byte_ms.is_none() && had_body_bytes {
                        timing.first_byte_ms = Some(record.duration_ms);
                    }
                    let first_response_ms = timing
                        .dns_ms
                        .unwrap_or(0)
                        .saturating_add(timing.connect_ms.unwrap_or(0))
                        .saturating_add(timing.tls_ms.unwrap_or(0))
                        .saturating_add(timing.send_ms.unwrap_or(0))
                        .saturating_add(timing.wait_ms.unwrap_or(0));
                    timing.receive_ms = Some(record.duration_ms.saturating_sub(first_response_ms));
                    timing.total_ms = record.duration_ms;
                }
                record.response_body_ref = response_body_ref.clone();
                if response_body_ref.is_some() {
                    record.set_response_body_content_encoding(content_encoding.as_deref());
                }
                if observation_partial {
                    record.mark_response_body_observation_partial();
                }
            });
            persist_socket_summary(state, &self.record_id, self.total_bytes);
            state.sse_hub.unregister(&self.record_id);
        }
        self.finished = true;
    }
}

const DEFAULT_MAX_SSE_EVENT_BUFFER_BYTES: usize = 256 * 1024;

pub struct SseTeeBody<B = Incoming> {
    inner: B,
    guard: SseTeeBodyDropGuard,
    plaintext_counter: SseEventCounter,
    event_decoder: SseEventBodyDecoder,
    flush_interval: Option<std::time::Duration>,
    flush_sleep: Option<Pin<Box<Sleep>>>,
}

enum SseEventBodyDecoder {
    Plaintext,
    Encoded(EncodedSseObserver),
    Unsupported,
    Disabled,
}

const SSE_OBSERVER_QUEUE_CAPACITY: usize = 64;

#[derive(Default)]
struct SseEventCounter {
    prev_byte: Option<u8>,
    event_size: usize,
    max_buffer_size: usize,
    overflowed: bool,
}

impl SseEventCounter {
    fn new(max_buffer_size: usize) -> Self {
        Self {
            max_buffer_size,
            ..Self::default()
        }
    }

    fn process(&mut self, data: &[u8]) -> usize {
        if data.is_empty() {
            return 0;
        }
        let mut event_count = 0usize;
        let mut i = 0;
        while i < data.len() {
            let Some(rel) = memchr(b'\n', &data[i..]) else {
                if !self.overflowed {
                    self.event_size = self.event_size.saturating_add(data.len() - i);
                    if self.max_buffer_size > 0 && self.event_size > self.max_buffer_size {
                        self.overflowed = true;
                    }
                }
                self.prev_byte = Some(*data.last().unwrap());
                return event_count;
            };
            let pos = i + rel;
            if pos > i && !self.overflowed {
                self.event_size = self.event_size.saturating_add(pos - i);
                if self.max_buffer_size > 0 && self.event_size > self.max_buffer_size {
                    self.overflowed = true;
                }
            }
            if pos > i {
                self.prev_byte = Some(data[pos - 1]);
            }
            if self.prev_byte == Some(b'\n') {
                if self.event_size > 0 {
                    event_count = event_count.saturating_add(1);
                }
                self.event_size = 0;
                self.overflowed = false;
                self.prev_byte = Some(b'\n');
            } else {
                if !self.overflowed {
                    self.event_size = self.event_size.saturating_add(1);
                    if self.max_buffer_size > 0 && self.event_size > self.max_buffer_size {
                        self.overflowed = true;
                    }
                }
                self.prev_byte = Some(b'\n');
            }
            i = pos + 1;
        }
        event_count
    }
}

struct EncodedSseObserver {
    sender: Option<tokio::sync::mpsc::Sender<Bytes>>,
    partial: Arc<AtomicBool>,
}

impl EncodedSseObserver {
    fn new(
        state: Arc<AdminState>,
        record_id: String,
        content_encoding: String,
        max_output_bytes: usize,
        max_buffer_size: usize,
    ) -> std::io::Result<Self> {
        let mut decoder = IncrementalContentDecoder::new(&content_encoding, max_output_bytes)?;
        let (sender, mut receiver) =
            tokio::sync::mpsc::channel::<Bytes>(SSE_OBSERVER_QUEUE_CAPACITY);
        let partial = Arc::new(AtomicBool::new(false));
        let partial_for_worker = partial.clone();
        tokio::spawn(async move {
            let mut counter = SseEventCounter::new(max_buffer_size);
            let mut event_count = 0usize;
            while let Some(bytes) = receiver.recv().await {
                match decoder.push(&bytes) {
                    Ok(decoded) => {
                        event_count = event_count.saturating_add(counter.process(&decoded));
                    }
                    Err(error) => {
                        partial_for_worker.store(true, Ordering::Relaxed);
                        tracing::debug!(%error, %record_id, "failed to decode SSE body in observer");
                        break;
                    }
                }
            }
            if !partial_for_worker.load(Ordering::Relaxed) {
                match decoder.finish() {
                    Ok(decoded) => {
                        event_count = event_count.saturating_add(counter.process(&decoded));
                    }
                    Err(error) => {
                        partial_for_worker.store(true, Ordering::Relaxed);
                        tracing::debug!(%error, %record_id, "failed to finalize SSE body observer");
                    }
                }
            }
            let observation_partial = partial_for_worker.load(Ordering::Relaxed);
            state.update_traffic_by_id(&record_id, move |record| {
                record.frame_count = record.frame_count.max(event_count);
                record.last_frame_id = record.last_frame_id.max(event_count as u64);
                if observation_partial {
                    record.mark_response_body_observation_partial();
                }
            });
        });
        Ok(Self {
            sender: Some(sender),
            partial,
        })
    }

    fn observe(&mut self, bytes: &Bytes) {
        let Some(sender) = self.sender.as_ref() else {
            return;
        };
        if sender.try_send(bytes.clone()).is_err() {
            self.partial.store(true, Ordering::Relaxed);
            self.sender = None;
        }
    }

    fn finish_nonblocking(&mut self) -> bool {
        self.sender.take();
        self.partial.load(Ordering::Relaxed)
    }
}

pub struct SseTeeOptions {
    pub traffic_type: Option<TrafficType>,
    pub file_writer: Option<BodyStreamWriter>,
    pub content_encoding: Option<String>,
    pub max_buffer_size: usize,
    pub max_decompress_output_bytes: usize,
}

impl<B> SseTeeBody<B>
where
    B: Body<Data = Bytes, Error = BodyError> + Unpin + Send + Sync + 'static,
{
    pub fn new(
        inner: B,
        admin_state: Option<Arc<AdminState>>,
        record_id: String,
        options: SseTeeOptions,
    ) -> Self {
        let SseTeeOptions {
            traffic_type,
            file_writer,
            content_encoding,
            max_buffer_size,
            max_decompress_output_bytes,
        } = options;
        let flush_interval = file_writer
            .as_ref()
            .map(|w| w.flush_interval())
            .filter(|d| !d.is_zero());
        let flush_sleep = flush_interval.map(|d| Box::pin(tokio::time::sleep(d)));

        let super_performance_mode = admin_state
            .as_ref()
            .is_some_and(|state| state.metadata_only(&record_id));
        if !super_performance_mode {
            if let Some(ref state) = admin_state {
                state.sse_hub.register(&record_id);
            }
        }
        let event_decoder = if super_performance_mode {
            SseEventBodyDecoder::Disabled
        } else {
            match (admin_state.as_ref(), content_encoding.as_deref()) {
                (_, None) => SseEventBodyDecoder::Plaintext,
                (Some(state), Some(encoding)) => EncodedSseObserver::new(
                    state.clone(),
                    record_id.clone(),
                    encoding.to_string(),
                    max_decompress_output_bytes,
                    max_buffer_size,
                )
                .map(SseEventBodyDecoder::Encoded)
                .unwrap_or(SseEventBodyDecoder::Unsupported),
                (None, Some(_)) => SseEventBodyDecoder::Unsupported,
            }
        };

        Self {
            inner,
            guard: SseTeeBodyDropGuard {
                admin_state,
                record_id,
                total_bytes: 0,
                finished: false,
                traffic_type,
                file_writer,
                content_encoding,
                observation_partial: false,
            },
            plaintext_counter: SseEventCounter::new(max_buffer_size),
            event_decoder,
            flush_interval,
            flush_sleep,
        }
    }

    pub fn boxed(self) -> BoxBody {
        BodyExt::boxed(self)
    }

    fn process_sse_chunk(&mut self, data: &[u8]) {
        let count = self.plaintext_counter.process(data);
        if let Some(ref state) = self.guard.admin_state {
            for _ in 0..count {
                state.sse_hub.add_receive_event(&self.guard.record_id);
            }
        }
    }

    fn process_sse_wire_chunk(&mut self, data: &Bytes) {
        if matches!(self.event_decoder, SseEventBodyDecoder::Plaintext) {
            self.process_sse_chunk(data);
            return;
        }
        if let SseEventBodyDecoder::Encoded(observer) = &mut self.event_decoder {
            observer.observe(data);
        }
    }

    fn finish_sse_event_decoder(&mut self) {
        if let SseEventBodyDecoder::Encoded(observer) = &mut self.event_decoder {
            self.guard.observation_partial |= observer.finish_nonblocking();
        }
    }
}

impl<B> Body for SseTeeBody<B>
where
    B: Body<Data = Bytes, Error = BodyError> + Unpin + Send + Sync + 'static,
{
    type Data = Bytes;
    type Error = BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.guard.finished {
            return Poll::Ready(None);
        }

        if let (Some(interval), Some(mut sleep_fut)) =
            (self.flush_interval, self.flush_sleep.take())
        {
            if sleep_fut.as_mut().poll(cx).is_ready() {
                if let Some(ref mut writer) = self.guard.file_writer {
                    let _ = writer.flush_buffered();
                }
                self.flush_sleep = Some(Box::pin(tokio::time::sleep(interval)));
            } else {
                self.flush_sleep = Some(sleep_fut);
            }
        }

        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    let had_body_bytes = self.guard.total_bytes > 0;
                    let len = data.len();
                    self.guard.total_bytes += len;
                    if !had_body_bytes && len > 0 {
                        if let Some(ref state) = self.guard.admin_state {
                            record_first_downstream_byte(state, &self.guard.record_id);
                        }
                    }

                    if let Some(ref state) = self.guard.admin_state {
                        state.usage.progress(&self.guard.record_id, 0, len as u64);
                        state.sse_hub.add_receive_bytes(&self.guard.record_id, len);
                        if let Some(traffic_type) = self.guard.traffic_type {
                            state
                                .metrics_collector
                                .add_bytes_received_by_type(traffic_type, len as u64);
                        } else {
                            state.metrics_collector.add_bytes_received(len as u64);
                        }
                    }

                    let should_force_flush = self
                        .guard
                        .admin_state
                        .as_ref()
                        .map(|state| state.sse_hub.should_force_flush(&self.guard.record_id))
                        .unwrap_or(false);

                    if let Some(ref mut writer) = self.guard.file_writer {
                        let _ = writer.write_chunk(data);
                        if should_force_flush {
                            let _ = writer.flush_buffered();
                        }
                    }

                    self.process_sse_wire_chunk(data);
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => {
                self.finish_sse_event_decoder();
                self.guard.store_body_and_update_record();
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                self.finish_sse_event_decoder();
                self.guard.store_body_and_update_record();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.guard.finished || self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

pub fn create_sse_tee_body<B>(
    body: B,
    admin_state: Option<Arc<AdminState>>,
    record_id: String,
    mut options: SseTeeOptions,
) -> SseTeeBody<B>
where
    B: Body<Data = Bytes, Error = BodyError> + Unpin + Send + Sync + 'static,
{
    options.max_buffer_size = options
        .max_buffer_size
        .min(DEFAULT_MAX_SSE_EVENT_BUFFER_BYTES);
    SseTeeBody::new(body, admin_state, record_id, options)
}

pub fn store_request_body(
    admin_state: &Option<Arc<AdminState>>,
    record_id: &str,
    body_data: &[u8],
    content_encoding: Option<&str>,
) -> StoredRequestBodies {
    if body_data.is_empty() {
        return StoredRequestBodies::default();
    }

    if let Some(ref state) = admin_state {
        if state.metadata_only(record_id) {
            return StoredRequestBodies::default();
        }
        if let Some(ref body_store) = state.body_store {
            let max_decompress_output_bytes = state
                .config_manager
                .as_ref()
                .and_then(|cm| cm.try_config())
                .map(|cfg| cfg.sandbox.limits.max_decompress_output_bytes)
                .unwrap_or(10 * 1024 * 1024);
            return store_buffered_request_bodies(
                &body_store.read(),
                record_id,
                body_data,
                content_encoding,
                max_decompress_output_bytes,
            );
        }
    }
    StoredRequestBodies::default()
}

pub fn store_response_body(
    admin_state: &Option<Arc<AdminState>>,
    record_id: &str,
    body_data: &[u8],
) -> Option<BodyRef> {
    if body_data.is_empty() {
        return None;
    }

    if let Some(ref state) = admin_state {
        if state.metadata_only(record_id) {
            return None;
        }
        if let Some(ref body_store) = state.body_store {
            return store_body_sync(body_store, record_id, "res", body_data);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_traffic::{BodyStore, TrafficDbStore};
    use parking_lot::RwLock;
    use std::io::Write;
    use std::time::Duration;
    #[test]
    fn tee_body_skips_connection_monitor_when_tracking_disabled() {
        let state = Arc::new(AdminState::new(0));
        let mut guard = TeeBodyDropGuard {
            capture_payload: true,
            admin_state: Some(state.clone()),
            record_id: "plain-http".to_string(),
            total_bytes: 128,
            pending_traffic_bytes: 64,
            finished: false,
            upstream_failed: false,
            buffer: BytesMut::new(),
            max_body_size: DEFAULT_MAX_BODY_BUFFER_SIZE,
            content_encoding: None,
            traffic_type: Some(TrafficType::Http),
            monitor_connection: false,
            response_headers_size: 0,
            file_writer: None,
        };
        guard.store_body_and_update_record();
        assert_eq!(state.connection_monitor.connection_count(), 0);
        assert!(state.connection_monitor.get_status("plain-http").is_none());
    }
    #[test]
    fn tee_body_updates_connection_monitor_when_tracking_enabled() {
        let state = Arc::new(AdminState::new(0));
        state.connection_monitor.register_connection("streaming");
        let mut guard = TeeBodyDropGuard {
            capture_payload: true,
            admin_state: Some(state.clone()),
            record_id: "streaming".to_string(),
            total_bytes: 128,
            pending_traffic_bytes: 64,
            finished: false,
            upstream_failed: false,
            buffer: BytesMut::new(),
            max_body_size: DEFAULT_MAX_BODY_BUFFER_SIZE,
            content_encoding: None,
            traffic_type: Some(TrafficType::Http),
            monitor_connection: true,
            response_headers_size: 0,
            file_writer: None,
        };
        guard.store_body_and_update_record();
        let status = state
            .connection_monitor
            .get_status("streaming")
            .expect("registered streaming connection should keep a final status");
        assert!(!status.is_open);
        assert_eq!(status.receive_bytes, 64);
    }
    #[tokio::test]
    async fn response_body_storage_waits_in_background_when_body_store_is_busy() {
        let (state, dir) = test_state_with_body_store("body-store-eventual");
        let body_store = state.body_store.as_ref().unwrap().clone();
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            "eventual-body".to_string(),
            "GET".to_string(),
            "http://example.test/eventual".to_string(),
        ));
        let busy_writer = body_store.write();
        let stored = store_response_body_or_schedule(
            state.clone(),
            body_store.clone(),
            "eventual-body".to_string(),
            Bytes::from_static(b"body"),
            None,
            1024 * 1024,
        );
        assert!(stored.primary.is_none());
        assert!(!dir.join("eventual-body_res").exists());
        drop(busy_writer);
        for _ in 0..50 {
            let body_ref = state
                .traffic_db_store
                .as_ref()
                .and_then(|store| store.get_by_id("eventual-body"))
                .and_then(|record| record.response_body_ref);
            if dir.join("eventual-body_res").exists() && body_ref.is_some() {
                let saved = std::fs::read(dir.join("eventual-body_res")).unwrap();
                assert_eq!(saved, b"body");
                let _ = std::fs::remove_dir_all(dir);
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = std::fs::remove_dir_all(dir);
        panic!("background body storage did not finish");
    }

    #[test]
    fn super_performance_mode_skips_request_and_response_body_storage() {
        let dir = std::env::temp_dir().join(format!(
            "bifrost-tee-super-performance-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let body_store = Arc::new(RwLock::new(BodyStore::new(
            dir.clone(),
            1024 * 1024,
            1,
            64 * 1024,
            Duration::from_secs(1),
        )));
        let state = Arc::new(
            AdminState::new(0)
                .with_body_store(body_store)
                .with_super_performance_mode(true),
        );
        persist_socket_summary(&state, "super-mode-body", 7);
        let admin_state = Some(state);

        let req_ref = store_request_body(&admin_state, "super-mode-body", b"request", None);
        let res_ref = store_response_body(&admin_state, "super-mode-body", b"response");

        assert!(req_ref.is_empty());
        assert!(res_ref.is_none());
        assert!(!dir.join("super-mode-body_req").exists());
        assert!(!dir.join("super-mode-body_res").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn super_performance_mode_skips_streaming_body_tee_storage() {
        let dir = std::env::temp_dir().join(format!(
            "bifrost-tee-super-performance-streaming-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let body_store = Arc::new(RwLock::new(BodyStore::new(
            dir.clone(),
            1024 * 1024,
            1,
            64 * 1024,
            Duration::from_secs(1),
        )));
        let state = Arc::new(
            AdminState::new(0)
                .with_body_store(body_store)
                .with_super_performance_mode(true),
        );

        let (request_body, capture) = create_request_tee_body(
            crate::server::full_body(Bytes::from_static(b"streaming-request")),
            Some(Arc::clone(&state)),
            "super-mode-stream".to_string(),
            None,
        );
        let request_bytes = request_body.collect().await.unwrap().to_bytes();

        let response_body = create_tee_body_with_store(
            crate::server::full_body(Bytes::from_static(b"streaming-response")),
            Some(state),
            "super-mode-stream".to_string(),
            TeeBodyCaptureOptions {
                max_body_size: Some(4),
                content_encoding: None,
                traffic_type: None,
                monitor_connection: false,
                response_headers_size: 0,
            },
        );
        let response_bytes = response_body.collect().await.unwrap().to_bytes();

        assert_eq!(request_bytes, Bytes::from_static(b"streaming-request"));
        assert_eq!(response_bytes, Bytes::from_static(b"streaming-response"));
        assert!(capture.clone_ref().is_none());
        assert!(capture.take().is_none());
        assert!(!dir.join("super-mode-stream_req").exists());
        assert!(!dir.join("super-mode-stream_res").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn test_state_with_body_store(prefix: &str) -> (Arc<AdminState>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "bifrost-tee-{prefix}-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let body_store = Arc::new(RwLock::new(BodyStore::new(
            dir.clone(),
            1024 * 1024,
            1,
            64 * 1024,
            Duration::from_millis(1),
        )));
        let traffic_store = TrafficDbStore::new(dir.join("traffic-db"), 100, 0, None).unwrap();
        (
            Arc::new(
                AdminState::new(0)
                    .with_body_store(body_store)
                    .with_traffic_db_store(traffic_store),
            ),
            dir,
        )
    }

    fn sse_options(
        traffic_type: Option<TrafficType>,
        file_writer: Option<BodyStreamWriter>,
        content_encoding: Option<String>,
        max_buffer_size: usize,
    ) -> SseTeeOptions {
        SseTeeOptions {
            traffic_type,
            file_writer,
            content_encoding,
            max_buffer_size,
            max_decompress_output_bytes: 1024,
        }
    }

    #[tokio::test]
    async fn sse_tee_persists_raw_and_derived_bodies_and_socket_summary() {
        let (state, dir) = test_state_with_body_store("sse");
        let record_id = "sse-covered";
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            record_id.into(),
            "GET".into(),
            "http://example.test/events".into(),
        ));
        let writer =
            start_body_stream(state.body_store.as_ref().unwrap(), record_id, "sse_raw").unwrap();
        let payload = Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: [DONE]\n\n",
        );
        let body = create_sse_tee_body(
            crate::server::full_body(payload.clone()),
            Some(state.clone()),
            record_id.into(),
            sse_options(Some(TrafficType::Http), Some(writer), None, 1024),
        );
        assert!(!body.is_end_stream());
        assert_eq!(body.size_hint().lower(), payload.len() as u64);
        let collected = body.boxed().collect().await.unwrap().to_bytes();
        assert_eq!(collected, payload);

        let mut record = state
            .traffic_db_store
            .as_ref()
            .and_then(|store| store.get_by_id(record_id))
            .expect("traffic record");
        for _ in 0..50 {
            if record.derived_response_body_ref.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            record = state
                .traffic_db_store
                .as_ref()
                .and_then(|store| store.get_by_id(record_id))
                .expect("traffic record");
        }
        assert!(record.response_body_ref.is_some());
        assert!(record.derived_response_body_ref.is_some());
        assert_eq!(record.frame_count, 2);
        assert_eq!(record.download_bytes, payload.len());
        assert!(state.sse_hub.get_socket_status(record_id).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn content_encoded_sse_counts_decoded_events() {
        let (state, dir) = test_state_with_body_store("compressed-sse-counts");
        let record_id = "compressed-sse-counts";
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            record_id.into(),
            "GET".into(),
            "http://example.test/events".into(),
        ));
        let writer =
            start_body_stream(state.body_store.as_ref().unwrap(), record_id, "sse_raw").unwrap();
        let plaintext = b"data: first\n\ndata: second\n\n";
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(plaintext).unwrap();
        let wire = Bytes::from(encoder.finish().unwrap());

        let body = create_sse_tee_body(
            crate::server::full_body(wire.clone()),
            Some(state.clone()),
            record_id.into(),
            sse_options(
                Some(TrafficType::Http),
                Some(writer),
                Some("gzip".to_string()),
                1024,
            ),
        );
        assert_eq!(body.boxed().collect().await.unwrap().to_bytes(), wire);

        let mut record = state
            .traffic_db_store
            .as_ref()
            .and_then(|store| store.get_by_id(record_id))
            .expect("traffic record");
        for _ in 0..50 {
            if record.frame_count == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            record = state
                .traffic_db_store
                .as_ref()
                .and_then(|store| store.get_by_id(record_id))
                .expect("traffic record");
        }
        assert_eq!(record.frame_count, 2);
        assert_eq!(record.last_frame_id, 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sse_chunk_parser_covers_split_boundaries_overflow_and_no_state() {
        let body = crate::server::full_body(Bytes::new());
        let mut tee = SseTeeBody::new(body, None, "none".into(), sse_options(None, None, None, 3));
        tee.process_sse_chunk(b"abcd");
        assert!(tee.plaintext_counter.overflowed);
        tee.process_sse_chunk(b"\n");
        tee.process_sse_chunk(b"\n");
        assert!(!tee.plaintext_counter.overflowed);
        tee.process_sse_chunk(b"x\n\n");
        assert_eq!(tee.plaintext_counter.event_size, 0);
        let collected = tee.boxed().collect().await.unwrap().to_bytes();
        assert!(collected.is_empty());

        let capped = create_sse_tee_body(
            crate::server::full_body(Bytes::new()),
            None,
            "capped".into(),
            sse_options(None, None, None, usize::MAX),
        );
        assert_eq!(
            capped.plaintext_counter.max_buffer_size,
            DEFAULT_MAX_SSE_EVENT_BUFFER_BYTES
        );
    }

    #[test]
    fn sse_event_counter_covers_empty_split_and_overflow_boundaries() {
        let mut counter = SseEventCounter::new(3);
        assert_eq!(counter.process(b""), 0);
        assert_eq!(counter.process(b"abcd"), 0);
        assert!(counter.overflowed);

        assert_eq!(counter.process(b"\n"), 0);
        assert_eq!(counter.process(b"\n"), 1);
        assert!(!counter.overflowed);

        assert_eq!(counter.process(b"abcd\n\n"), 1);
        assert!(!counter.overflowed);
        assert_eq!(counter.process(b"x\r"), 0);
        assert_eq!(counter.process(b"\n\n"), 1);
    }

    #[tokio::test]
    async fn sse_tee_marks_partial_observation_on_decode_failure() {
        let (state, dir) = test_state_with_body_store("partial-sse-observation");
        let record_id = "partial-sse-observation";
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            record_id.into(),
            "GET".into(),
            "http://example.test/events".into(),
        ));

        let mut tee = SseTeeBody::new(
            crate::server::full_body(Bytes::new()),
            Some(state.clone()),
            record_id.into(),
            sse_options(None, None, Some("gzip".to_string()), 1024),
        );
        tee.process_sse_wire_chunk(&Bytes::from_static(b"not gzip"));

        for _ in 0..50 {
            let marked = state
                .traffic_db_store
                .as_ref()
                .and_then(|store| store.get_by_id(record_id))
                .and_then(|record| record.body_metadata)
                .and_then(|metadata| metadata.response)
                .is_some_and(|metadata| metadata.observation_partial);
            if marked {
                break;
            }
            tokio::task::yield_now().await;
        }
        tee.finish_sse_event_decoder();
        tee.process_sse_wire_chunk(&Bytes::from_static(b"ignored after finish"));
        tee.guard.store_body_and_update_record();

        let record = state
            .traffic_db_store
            .as_ref()
            .and_then(|store| store.get_by_id(record_id))
            .expect("traffic record");
        assert!(
            record
                .body_metadata
                .as_ref()
                .and_then(|metadata| metadata.response.as_ref())
                .is_some_and(|metadata| metadata.observation_partial),
            "decode failure must be visible as a partial SSE observation"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn encoded_sse_observer_marks_partial_when_queue_is_full() {
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        let partial = Arc::new(AtomicBool::new(false));
        let mut observer = EncodedSseObserver {
            sender: Some(sender),
            partial: partial.clone(),
        };

        observer.observe(&Bytes::from_static(b"first"));
        observer.observe(&Bytes::from_static(b"second"));

        assert!(partial.load(Ordering::Relaxed));
        assert!(observer.sender.is_none());
    }

    #[tokio::test]
    async fn encoded_sse_without_state_is_unsupported_and_super_mode_is_disabled() {
        let mut unsupported = SseTeeBody::new(
            crate::server::full_body(Bytes::new()),
            None,
            "unsupported".into(),
            sse_options(None, None, Some("gzip".to_string()), 1024),
        );
        unsupported.process_sse_wire_chunk(&Bytes::from_static(b"ignored"));
        unsupported.finish_sse_event_decoder();
        assert!(matches!(
            unsupported.event_decoder,
            SseEventBodyDecoder::Unsupported
        ));

        let state = Arc::new(AdminState::new(0).with_super_performance_mode(true));
        let mut disabled = SseTeeBody::new(
            crate::server::full_body(Bytes::new()),
            Some(state),
            "disabled".into(),
            sse_options(None, None, Some("gzip".to_string()), 1024),
        );
        disabled.process_sse_wire_chunk(&Bytes::from_static(b"ignored"));
        disabled.finish_sse_event_decoder();
        assert!(matches!(
            disabled.event_decoder,
            SseEventBodyDecoder::Disabled
        ));
    }

    #[tokio::test]
    async fn normal_request_response_and_metrics_tee_paths_store_and_forward() {
        let (state, dir) = test_state_with_body_store("normal");
        let record_id = "normal-covered";
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            record_id.into(),
            "POST".into(),
            "http://example.test/".into(),
        ));

        let (request, capture) = create_request_tee_body(
            crate::server::full_body(Bytes::from_static(b"request-body")),
            Some(state.clone()),
            record_id.into(),
            None,
        );
        assert_eq!(request.size_hint().lower(), 12);
        assert_eq!(
            request.collect().await.unwrap().to_bytes(),
            Bytes::from_static(b"request-body")
        );
        assert!(capture.clone_ref().is_some());
        let response = create_tee_body_with_store(
            crate::server::full_body(Bytes::from_static(b"response-body")),
            Some(state.clone()),
            record_id.into(),
            TeeBodyCaptureOptions {
                max_body_size: Some(1024),
                content_encoding: None,
                traffic_type: None,
                monitor_connection: false,
                response_headers_size: 10,
            },
        );
        assert_eq!(
            response.collect().await.unwrap().to_bytes(),
            Bytes::from_static(b"response-body")
        );
        let metrics = create_metrics_body(
            crate::server::full_body(Bytes::from_static(b"metrics")),
            Some(state.clone()),
            Some(TrafficType::Http),
        );
        assert_eq!(
            metrics.collect().await.unwrap().to_bytes(),
            Bytes::from_static(b"metrics")
        );
        let record = state
            .traffic_db_store
            .as_ref()
            .and_then(|store| store.get_by_id(record_id))
            .expect("traffic record");
        assert!(record.request_body_ref.is_some());
        assert!(record.response_body_ref.is_some());
        assert!(
            store_request_body(&Some(state.clone()), "direct", b"request", None)
                .into_primary()
                .is_some()
        );
        assert!(store_response_body(&Some(state), "direct", b"response").is_some());
        assert!(store_request_body(&None, "none", b"request", None).is_empty());
        assert!(store_response_body(&None, "none", b"response").is_none());
        assert!(store_request_body(&None, "empty", b"", None).is_empty());
        assert!(store_response_body(&None, "empty", b"").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn request_tee_persists_content_encoding_updated_after_body_completion() {
        let (state, dir) = test_state_with_body_store("request-encoding-update");
        let record_id = "request-encoding-update";
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            record_id.into(),
            "POST".into(),
            "https://example.test/".into(),
        ));

        let (request, capture) = create_request_tee_body(
            crate::server::full_body(Bytes::from_static(b"gzip-wire-bytes")),
            Some(state.clone()),
            record_id.into(),
            None,
        );
        assert_eq!(
            request.collect().await.unwrap().to_bytes(),
            Bytes::from_static(b"gzip-wire-bytes")
        );
        capture.set_content_encoding(Some("gzip".to_string()));

        let record = state
            .traffic_db_store
            .as_ref()
            .and_then(|store| store.get_by_id(record_id))
            .expect("traffic record");
        assert!(record.request_body_ref.is_some());
        assert_eq!(
            record.request_body_content_encoding().as_deref(),
            Some("gzip")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn request_tee_clears_encoding_without_clearing_completed_body() {
        let (state, dir) = test_state_with_body_store("request-encoding-clear");
        let record_id = "request-encoding-clear";
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            record_id.into(),
            "POST".into(),
            "https://example.test/".into(),
        ));
        let plaintext = Bytes::from_static(b"plain-request-body");
        let (request, capture) = create_request_tee_body(
            crate::server::full_body(plaintext.clone()),
            Some(state.clone()),
            record_id.into(),
            Some("gzip".to_string()),
        );
        assert_eq!(request.collect().await.unwrap().to_bytes(), plaintext);

        capture.set_content_encoding(None);

        let record = state
            .traffic_db_store
            .as_ref()
            .and_then(|store| store.get_by_id(record_id))
            .expect("traffic record");
        assert!(record.request_body_ref.is_some());
        assert_eq!(record.request_body_content_encoding(), None);
        let stored = state
            .body_store
            .as_ref()
            .and_then(|store| {
                store
                    .read()
                    .load_bytes(record.request_body_ref.as_ref().unwrap())
            })
            .expect("stored request body");
        assert_eq!(stored, plaintext.as_ref());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn streaming_body_refs_persist_their_content_encoding() {
        let (state, dir) = test_state_with_body_store("content-encoded");
        let record_id = "content-encoded-stream";
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            record_id.into(),
            "POST".into(),
            "http://example.test/".into(),
        ));

        let request_wire = Bytes::from_static(b"request-wire");
        let (request, _) = create_request_tee_body(
            crate::server::full_body(request_wire.clone()),
            Some(state.clone()),
            record_id.into(),
            Some("gzip".to_string()),
        );
        assert_eq!(request.collect().await.unwrap().to_bytes(), request_wire);

        let response_wire = Bytes::from_static(b"response-wire");
        let response = create_tee_body_with_store(
            crate::server::full_body(response_wire.clone()),
            Some(state.clone()),
            record_id.into(),
            TeeBodyCaptureOptions {
                max_body_size: Some(1),
                content_encoding: Some("br".to_string()),
                traffic_type: None,
                monitor_connection: false,
                response_headers_size: 0,
            },
        );
        assert_eq!(response.collect().await.unwrap().to_bytes(), response_wire);

        let record = state
            .traffic_db_store
            .as_ref()
            .and_then(|store| store.get_by_id(record_id))
            .expect("traffic record");
        let request_ref = record.request_body_ref.as_ref().expect("request body ref");
        let response_ref = record
            .response_body_ref
            .as_ref()
            .expect("response body ref");
        assert_eq!(request_ref.content_encoding(), None);
        assert_eq!(response_ref.content_encoding(), None);
        assert_eq!(
            record.request_body_content_encoding().as_deref(),
            Some("gzip")
        );
        assert_eq!(
            record.response_body_content_encoding().as_deref(),
            Some("br")
        );
        assert!(!dir
            .join(format!("{record_id}_req.content-encoding"))
            .exists());
        assert!(!dir
            .join(format!("{record_id}_res.content-encoding"))
            .exists());
        let store = state.body_store.as_ref().expect("body store").read();
        assert_eq!(
            store.load_bytes(request_ref).as_deref(),
            Some(request_wire.as_ref())
        );
        assert_eq!(
            store.load_bytes(response_ref).as_deref(),
            Some(response_wire.as_ref())
        );
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn overlong_encoding_is_ignored_without_losing_wire_bodies() {
        let (state, dir) = test_state_with_body_store("invalid-content-encoding");
        let record_id = "invalid-content-encoding";
        state.record_traffic(bifrost_traffic::TrafficRecord::new(
            record_id.into(),
            "POST".into(),
            "http://example.test/events".into(),
        ));
        let invalid_encoding = "gzip,".repeat(80);

        let (request, _) = create_request_tee_body(
            crate::server::full_body(Bytes::from_static(b"request-wire")),
            Some(state.clone()),
            record_id.into(),
            Some(invalid_encoding.clone()),
        );
        request.collect().await.unwrap();

        let response = create_tee_body_with_store(
            crate::server::full_body(Bytes::from_static(b"response-wire")),
            Some(state.clone()),
            record_id.into(),
            TeeBodyCaptureOptions {
                max_body_size: Some(1),
                content_encoding: Some(invalid_encoding.clone()),
                traffic_type: None,
                monitor_connection: false,
                response_headers_size: 0,
            },
        );
        response.collect().await.unwrap();

        let writer =
            start_body_stream(state.body_store.as_ref().unwrap(), record_id, "sse_raw").unwrap();
        let sse = create_sse_tee_body(
            crate::server::full_body(Bytes::from_static(b"data: event\n\n")),
            Some(state.clone()),
            record_id.into(),
            sse_options(
                Some(TrafficType::Http),
                Some(writer),
                Some(invalid_encoding),
                1024,
            ),
        );
        sse.boxed().collect().await.unwrap();

        let record = state
            .traffic_db_store
            .as_ref()
            .and_then(|store| store.get_by_id(record_id))
            .unwrap();
        assert!(record.request_body_ref.is_some());
        assert!(record.response_body_ref.is_some());
        assert_eq!(record.request_body_content_encoding(), None);
        assert_eq!(record.response_body_content_encoding(), None);
        assert!(!dir
            .join(format!("{record_id}_req.content-encoding"))
            .exists());
        assert!(!dir
            .join(format!("{record_id}_res.content-encoding"))
            .exists());
        assert!(!dir
            .join(format!("{record_id}_sse_raw.content-encoding"))
            .exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
