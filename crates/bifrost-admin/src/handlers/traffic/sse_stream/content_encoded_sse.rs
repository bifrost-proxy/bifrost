use super::super::body::configured_decompress_output_bytes;
use super::*;
use crate::handlers::network_body::content_encoding_is_supported;

pub use bifrost_traffic::IncrementalContentDecoder;

async fn emit_decoded_events(
    decoded: &[u8],
    parser: &mut SseIncrementalParser,
    seq: &mut u64,
    batch: &mut Vec<crate::sse::SseEvent>,
    batch_size: usize,
    last_event_was_finish: &mut bool,
    tx: &tokio::sync::mpsc::Sender<bytes::Bytes>,
) -> Result<(), ()> {
    let mut produced = Vec::new();
    parser.push_bytes(decoded, &mut produced);
    for raw in produced {
        *seq = seq.saturating_add(1);
        let event = sse_event_from_raw(*seq, now_ms(), raw);
        *last_event_was_finish = event.event.as_deref() == Some("finish");
        if batch_size <= 1 {
            if tx
                .send(bytes::Bytes::from(sse_json_line(&event)))
                .await
                .is_err()
            {
                return Err(());
            }
        } else {
            batch.push(event);
            if batch.len() >= batch_size {
                let payload = sse_json_batch_line(batch);
                batch.clear();
                if tx.send(bytes::Bytes::from(payload)).await.is_err() {
                    return Err(());
                }
            }
        }
    }
    Ok(())
}

async fn emit_limit_error(
    max_output_bytes: usize,
    seq: &mut u64,
    batch: &mut Vec<crate::sse::SseEvent>,
    batch_size: usize,
    tx: &tokio::sync::mpsc::Sender<bytes::Bytes>,
) {
    *seq = seq.saturating_add(1);
    let error_event = crate::sse::SseEvent {
        seq: *seq,
        ts: now_ms(),
        id: None,
        event: Some("error".to_string()),
        retry: None,
        data: format!(
            "decoded SSE body exceeds the configured {} byte limit",
            max_output_bytes
        ),
        raw: None,
        parse_error: true,
    };
    if batch_size <= 1 {
        let _ = tx
            .send(bytes::Bytes::from(sse_json_line(&error_event)))
            .await;
    } else {
        batch.push(error_event);
        let _ = tx
            .send(bytes::Bytes::from(sse_json_batch_line(batch)))
            .await;
    }
}

async fn emit_decode_error(
    seq: &mut u64,
    batch: &mut Vec<crate::sse::SseEvent>,
    batch_size: usize,
    tx: &tokio::sync::mpsc::Sender<bytes::Bytes>,
) {
    *seq = seq.saturating_add(1);
    let error_event = crate::sse::SseEvent {
        seq: *seq,
        ts: now_ms(),
        id: None,
        event: Some("error".to_string()),
        retry: None,
        data: "failed to decode content-encoded SSE body".to_string(),
        raw: None,
        parse_error: true,
    };
    if batch_size <= 1 {
        let _ = tx
            .send(bytes::Bytes::from(sse_json_line(&error_event)))
            .await;
    } else {
        batch.push(error_event);
        let _ = tx
            .send(bytes::Bytes::from(sse_json_batch_line(batch)))
            .await;
    }
}

pub(super) async fn stream_content_encoded_sse_events_with_encoding(
    state: SharedAdminState,
    connection_id: &str,
    body_ref: BodyRef,
    metadata_content_encoding: Option<String>,
    options: SseStreamOptions,
    tail_bytes: usize,
    tx: tokio::sync::mpsc::Sender<bytes::Bytes>,
) -> Result<(), ()> {
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    use tokio::time::{sleep, Duration};

    let SseStreamOptions { from, batch_size } = options;
    let max_output_bytes = configured_decompress_output_bytes(&state).await;
    let Some(content_encoding) = crate::handlers::network_body::stored_body_content_encoding(
        &body_ref,
        metadata_content_encoding.as_deref(),
    ) else {
        return Ok(());
    };
    if !content_encoding_is_supported(&content_encoding) {
        return Ok(());
    }

    let (path, start_offset, fixed_end) = match body_ref {
        BodyRef::File { path, .. } => (path, 0, None),
        BodyRef::FileRange {
            path, offset, size, ..
        } => (path, offset, Some(offset.saturating_add(size as u64))),
        BodyRef::Inline { .. } => return Ok(()),
    };
    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(_) => return Ok(()),
    };
    if file
        .seek(std::io::SeekFrom::Start(start_offset))
        .await
        .is_err()
    {
        return Ok(());
    }

    let mut decoder = match IncrementalContentDecoder::new(&content_encoding, max_output_bytes) {
        Ok(decoder) => decoder,
        Err(_) => return Ok(()),
    };
    let mut parser = SseIncrementalParser::new();
    let mut seq = 0u64;
    let mut batch = Vec::new();
    let batch_size = batch_size.max(1);
    let mut last_force_flush_refresh = Instant::now();
    let mut closed_eof_retries = 0u8;
    let mut saw_closed = false;
    let mut last_event_was_finish = false;
    let mut offset = start_offset;
    let mut buf = vec![0u8; 8192];
    let mut tail_pending = (from == SseStreamFrom::Tail).then(Vec::new);
    loop {
        if last_force_flush_refresh.elapsed() >= Duration::from_secs(5) {
            state.sse_hub.request_force_flush(connection_id, 30_000);
            last_force_flush_refresh = Instant::now();
        }

        let is_open = state.sse_hub.is_open(connection_id).unwrap_or(false);
        if !is_open {
            saw_closed = true;
        }
        if let Some(end) = fixed_end {
            if offset >= end {
                break;
            }
        }

        let to_read = fixed_end
            .map(|end| (end.saturating_sub(offset) as usize).min(buf.len()))
            .unwrap_or(buf.len());
        let read = if to_read == 0 {
            0
        } else {
            file.read(&mut buf[..to_read]).await.unwrap_or_default()
        };

        if read > 0 {
            closed_eof_retries = 0;
            offset = offset.saturating_add(read as u64);
            match decoder.push(&buf[..read]) {
                Ok(decoded) => {
                    if let Some(pending) = &mut tail_pending {
                        pending.extend_from_slice(&decoded);
                    } else if emit_decoded_events(
                        &decoded,
                        &mut parser,
                        &mut seq,
                        &mut batch,
                        batch_size,
                        &mut last_event_was_finish,
                        &tx,
                    )
                    .await
                    .is_err()
                    {
                        return Ok(());
                    }
                }
                Err(_) if decoder.exceeded_limit() => {
                    emit_limit_error(max_output_bytes, &mut seq, &mut batch, batch_size, &tx).await;
                    return Ok(());
                }
                Err(_) => {
                    emit_decode_error(&mut seq, &mut batch, batch_size, &tx).await;
                    return Ok(());
                }
            }
            continue;
        }

        let trailing = decoder.take_output();
        if !trailing.is_empty() {
            if let Some(pending) = &mut tail_pending {
                pending.extend_from_slice(&trailing);
            } else if emit_decoded_events(
                &trailing,
                &mut parser,
                &mut seq,
                &mut batch,
                batch_size,
                &mut last_event_was_finish,
                &tx,
            )
            .await
            .is_err()
            {
                return Ok(());
            }
        }

        if let Some(pending) = tail_pending.take() {
            let start = pending.len().saturating_sub(tail_bytes);
            if emit_decoded_events(
                &pending[start..],
                &mut parser,
                &mut seq,
                &mut batch,
                batch_size,
                &mut last_event_was_finish,
                &tx,
            )
            .await
            .is_err()
            {
                return Ok(());
            }
        }

        if fixed_end.is_some() {
            break;
        }
        if !is_open {
            closed_eof_retries = closed_eof_retries.saturating_add(1);
            if closed_eof_retries >= 10 {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        } else {
            closed_eof_retries = 0;
            sleep(Duration::from_millis(100)).await;
        }
    }

    match decoder.finish() {
        Ok(trailing) => {
            if !trailing.is_empty()
                && emit_decoded_events(
                    &trailing,
                    &mut parser,
                    &mut seq,
                    &mut batch,
                    batch_size,
                    &mut last_event_was_finish,
                    &tx,
                )
                .await
                .is_err()
            {
                return Ok(());
            }
        }
        Err(_) if decoder.exceeded_limit() => {
            emit_limit_error(max_output_bytes, &mut seq, &mut batch, batch_size, &tx).await;
            return Ok(());
        }
        Err(_) => {
            emit_decode_error(&mut seq, &mut batch, batch_size, &tx).await;
            return Ok(());
        }
    }

    if let Some(raw) = parser.finish() {
        seq = seq.saturating_add(1);
        let event = sse_event_from_raw(seq, now_ms(), raw);
        last_event_was_finish = event.event.as_deref() == Some("finish");
        if batch_size <= 1 {
            let _ = tx.send(bytes::Bytes::from(sse_json_line(&event))).await;
        } else {
            batch.push(event);
        }
    }

    if should_emit_synthetic_finish(fixed_end, saw_closed, last_event_was_finish) {
        seq = seq.saturating_add(1);
        let finish_event = crate::sse::SseEvent {
            seq,
            ts: now_ms(),
            id: None,
            event: Some("finish".to_string()),
            retry: None,
            data: String::new(),
            raw: None,
            parse_error: false,
        };
        if batch_size <= 1 {
            let _ = tx
                .send(bytes::Bytes::from(sse_json_line(&finish_event)))
                .await;
        } else {
            batch.push(finish_event);
        }
    }
    if batch_size > 1 && !batch.is_empty() {
        let _ = tx
            .send(bytes::Bytes::from(sse_json_batch_line(&batch)))
            .await;
    }
    Ok(())
}

#[cfg(test)]
pub(super) async fn stream_content_encoded_sse_events(
    state: SharedAdminState,
    connection_id: &str,
    body_ref: BodyRef,
    from: SseStreamFrom,
    batch_size: usize,
    tail_bytes: usize,
    tx: tokio::sync::mpsc::Sender<bytes::Bytes>,
) -> Result<(), ()> {
    stream_content_encoded_sse_events_with_encoding(
        state,
        connection_id,
        body_ref,
        None,
        SseStreamOptions { from, batch_size },
        tail_bytes,
        tx,
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Arc;

    use super::{emit_decode_error, emit_decoded_events, stream_content_encoded_sse_events};
    use crate::handlers::traffic::sse_stream::{SseIncrementalParser, SseStreamFrom};
    use crate::{AdminState, BodyRef};

    #[tokio::test]
    async fn truncated_encoded_sse_emits_error_without_synthetic_finish() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("truncated-sse.gz");
        let plaintext = b"data: delivered event\n\n";
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(plaintext).unwrap();
        let mut wire = encoder.finish().unwrap();
        wire.truncate(wire.len() - 4);
        std::fs::write(&path, &wire).unwrap();
        let body_ref = BodyRef::FileRange {
            path: path.to_string_lossy().to_string(),
            offset: 0,
            size: wire.len(),
        }
        .with_content_encoding(Some("gzip"))
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);

        stream_content_encoded_sse_events(
            Arc::new(AdminState::new(0)),
            "truncated-sse",
            body_ref,
            SseStreamFrom::Begin,
            1,
            1024,
            tx,
        )
        .await
        .unwrap();

        let mut output = String::new();
        while let Some(bytes) = rx.recv().await {
            output.push_str(std::str::from_utf8(&bytes).unwrap());
        }
        assert!(output.contains("delivered event"));
        assert!(output.contains("\"event\":\"error\""));
        assert!(!output.contains("\"event\":\"finish\""));
    }

    #[tokio::test]
    async fn decoded_event_delivery_reports_closed_single_and_batch_channels() {
        for batch_size in [1, 2] {
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            drop(rx);
            let mut parser = SseIncrementalParser::new();
            let mut seq = 0;
            let mut batch = Vec::new();
            let mut last_event_was_finish = false;

            assert!(emit_decoded_events(
                b"data: cannot deliver\n\ndata: second event\n\n",
                &mut parser,
                &mut seq,
                &mut batch,
                batch_size,
                &mut last_event_was_finish,
                &tx,
            )
            .await
            .is_err());
        }
    }

    #[tokio::test]
    async fn decode_error_is_flushed_as_a_batch() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut seq = 0;
        let mut batch = Vec::new();

        emit_decode_error(&mut seq, &mut batch, 2, &tx).await;

        let payload = rx.recv().await.unwrap();
        assert!(std::str::from_utf8(&payload)
            .unwrap()
            .contains("failed to decode content-encoded SSE body"));
    }
}
