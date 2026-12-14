use std::{
    borrow::Cow,
    fs::File,
    io::{Cursor, Read, Seek, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use axum::body::Bytes;
use base64::{Engine, engine::general_purpose::STANDARD};
use blackbox_core::{HttpMetadata, TokenUsage};
use futures_util::{Stream, StreamExt, pin_mut};
use serde_json::{Value, json};
use tokio::{
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
    time::Instant,
};

use crate::{
    Error, Provider,
    budget::{self, Budget, Reservation},
    usage,
};

/// Why a recording copy was abandoned while live traffic continued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Omission {
    /// This stream queued more than `QUEUE_LIMIT` for the recorder.
    Queue,
    /// The shared memory budget had no room.
    Budget,
}

impl Omission {
    pub(crate) fn placeholder(self, bytes: u64) -> Value {
        let reason = match self {
            Self::Queue => "recorder fell behind the stream; body not recorded",
            Self::Budget => "recorder memory budget exhausted; body not recorded",
        };
        json!({"omitted": reason, "bytes": bytes})
    }
}

enum Frame {
    /// A chunk and the budget it holds until the recorder has stored it.
    Data(Bytes, Reservation),
    /// No more data follows; the copy is abandoned for this reason.
    Overflow(Omission),
    End,
    Failed,
}

/// Bytes a stream may have queued for the recorder. Past this the copy is
/// abandoned rather than letting memory grow or slowing live traffic.
pub(crate) const QUEUE_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Default)]
struct Counters {
    queued: AtomicU64,
    total: AtomicU64,
}

pub(crate) struct Capture {
    frames: UnboundedReceiver<Frame>,
    counters: Arc<Counters>,
    expected: Option<u64>,
}

/// Only the HTTP consumer polls the source. Enqueueing a refcounted copy never
/// waits on the recorder: each chunk takes budget without waiting, at most
/// `QUEUE_LIMIT` bytes wait in the queue, and otherwise the copy is dropped.
/// Dropping the HTTP body also drops the upstream stream.
pub(crate) fn tee<S, E>(
    source: S,
    expected: Option<u64>,
    budget: Budget,
) -> (impl Stream<Item = Result<Bytes, E>>, Capture)
where
    S: Stream<Item = Result<Bytes, E>>,
{
    let (tx, frames) = unbounded_channel();
    let counters = Arc::new(Counters::default());
    let shared = counters.clone();
    let forward = async_stream::stream! {
        pin_mut!(source);
        let mut overflowed = false;
        while let Some(item) = source.next().await {
            match item {
                Ok(bytes) => {
                    let len = bytes.len() as u64;
                    shared.total.fetch_add(len, Ordering::Relaxed);
                    if !overflowed {
                        // Only this producer adds; the recorder only subtracts.
                        let reason = if shared.queued.load(Ordering::Acquire) + len > QUEUE_LIMIT {
                            Some(Omission::Queue)
                        } else if let Some(reservation) = budget.try_reserve(len) {
                            shared.queued.fetch_add(len, Ordering::AcqRel);
                            let _ = tx.send(Frame::Data(bytes.clone(), reservation));
                            None
                        } else {
                            Some(Omission::Budget)
                        };
                        if let Some(reason) = reason {
                            overflowed = true;
                            match reason {
                                Omission::Queue => budget.note_omitted_queue(),
                                Omission::Budget => budget.note_omitted_budget(),
                            }
                            let _ = tx.send(Frame::Overflow(reason));
                        }
                    }
                    yield Ok(bytes);
                }
                Err(error) => {
                    let _ = tx.send(Frame::Failed);
                    yield Err(error);
                    return;
                }
            }
        }
        let _ = tx.send(Frame::End);
    };
    (
        forward,
        Capture {
            frames,
            counters,
            expected,
        },
    )
}

/// Bodies above this size are forwarded in full but recorded as a size placeholder.
/// It matches the largest request the Anthropic API accepts.
pub(crate) const RECORD_LIMIT: u64 = 32 * 1024 * 1024;

pub(crate) fn omitted(bytes: u64) -> Value {
    json!({"omitted": "body exceeds the 32 MiB recording limit", "bytes": bytes})
}

/// Whether `body` is a size placeholder for a body that was not recorded.
pub(crate) fn is_placeholder(body: &Value) -> bool {
    body.as_object().is_some_and(|o| {
        o.len() == 2 && o.get("omitted").is_some_and(Value::is_string) && o.contains_key("bytes")
    })
}

/// Spill the in-memory part of a capture to disk once it reaches this size.
const SPILL_AT: usize = 1024 * 1024;

/// A fully received recording copy, spilled to disk past 1 MiB. The part
/// still in memory keeps its budget until the copy is stored or dropped.
pub(crate) struct Collected {
    spool: Option<File>,
    pending: Vec<u8>,
    pending_reservation: Reservation,
    total: u64,
    end: bool,
    failed: bool,
    omission: Option<Omission>,
    expected: Option<u64>,
}

impl Capture {
    /// Drain the copy as it arrives. This never waits for a recording permit, so
    /// queued frames stay small however many exchanges are finishing.
    pub(crate) async fn collect(mut self) -> Result<Collected, Error> {
        let mut out = Collected {
            spool: None,
            pending: Vec::new(),
            pending_reservation: Reservation::default(),
            total: 0,
            end: false,
            failed: false,
            omission: None,
            expected: self.expected,
        };
        while let Some(frame) = self.frames.recv().await {
            match frame {
                Frame::Overflow(reason) => {
                    out.omission = Some(reason);
                    out.pending = Vec::new();
                    out.pending_reservation.release();
                    out.spool = None;
                }
                Frame::Data(..) if out.omission.is_some() => {}
                Frame::Data(chunk, reservation) => {
                    self.counters
                        .queued
                        .fetch_sub(chunk.len() as u64, Ordering::AcqRel);
                    out.total += chunk.len() as u64;
                    if out.total > RECORD_LIMIT {
                        // Past the limit only the size is recorded. Release the copy.
                        out.pending = Vec::new();
                        out.pending_reservation.release();
                        out.spool = None;
                        continue;
                    }
                    out.pending.extend_from_slice(&chunk);
                    out.pending_reservation.merge(reservation);
                    if out.pending.len() >= SPILL_AT {
                        let batch = std::mem::take(&mut out.pending);
                        let spool = out.spool.take();
                        out.spool = Some(
                            tokio::task::spawn_blocking(move || {
                                let mut file = match spool {
                                    Some(file) => file,
                                    None => tempfile::tempfile()?,
                                };
                                file.write_all(&batch)?;
                                Ok::<_, std::io::Error>(file)
                            })
                            .await??,
                        );
                        out.pending_reservation.release();
                    }
                }
                Frame::End => {
                    out.end = true;
                    break;
                }
                Frame::Failed => {
                    out.failed = true;
                    break;
                }
            }
        }
        // The wire total includes bytes never queued after an overflow.
        out.total = self.counters.total.load(Ordering::Relaxed);
        Ok(out)
    }

    #[cfg(test)]
    pub(crate) async fn finish(
        self,
        http: HttpMetadata,
        provider: Option<Provider>,
        budget: &Budget,
    ) -> Result<(Value, Option<TokenUsage>, HttpMetadata), Error> {
        let recorded = self.collect().await?.record(http, provider, budget).await?;
        Ok((recorded.body, recorded.usage, recorded.http))
    }
}

impl Collected {
    /// Load, decode, and parse the copy under a budget reservation. Callers
    /// also limit how many run at once. If the budget stays full for
    /// `FINALIZE_WAIT`, a placeholder is stored instead of the body.
    pub(crate) async fn record(
        mut self,
        mut http: HttpMetadata,
        provider: Option<Provider>,
        budget: &Budget,
    ) -> Result<Recorded, Error> {
        // Hyper may stop polling after Content-Length bytes, without an EOF poll.
        http.complete = !self.failed && self.expected.map_or(self.end, |len| len == self.total);
        if let Some(reason) = self.omission {
            return Ok(Recorded::bare(
                reason.placeholder(self.total),
                http,
                self.total,
            ));
        }
        if self.total > RECORD_LIMIT {
            return Ok(Recorded::bare(omitted(self.total), http, self.total));
        }
        let total = self.total;
        let deadline = Instant::now() + budget::FINALIZE_WAIT;
        let pending_held = std::mem::take(&mut self.pending_reservation);
        // Loading the spool allocates a complete new buffer while the pending
        // tail is still alive. Reserve for both buffers until the copy is done.
        let has_spool = self.spool.is_some();
        let load = if has_spool { self.total } else { 0 };
        let more = if load.saturating_add(pending_held.bytes()) > budget.stats().budget_bytes {
            None
        } else {
            budget
                .reserve_until(load, pending_held.bytes(), deadline)
                .await
        };
        let load_held = match more {
            Some(more) if more.bytes() == load => more,
            _ => {
                budget.note_omitted_budget();
                return Ok(Recorded::bare(
                    Omission::Budget.placeholder(self.total),
                    http,
                    self.total,
                ));
            }
        };
        let (bytes, http) = tokio::task::spawn_blocking(move || {
            let bytes = match self.spool {
                None => self.pending,
                Some(mut file) => {
                    file.rewind()?;
                    let mut bytes = vec![0; self.total as usize];
                    let spool_len =
                        bytes.len().checked_sub(self.pending.len()).ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "capture tail exceeds total",
                            )
                        })?;
                    file.read_exact(&mut bytes[..spool_len])?;
                    bytes[spool_len..].copy_from_slice(&self.pending);
                    bytes
                }
            };
            Ok::<_, Error>((Bytes::from(bytes), http))
        })
        .await??;
        let held = if has_spool {
            drop(pending_held);
            load_held
        } else {
            pending_held
        };
        let (inspection, parsed) =
            inspect_within(bytes, &http, provider, budget, held.bytes(), deadline).await?;
        // The loaded wire bytes are freed now; the parsed value lives on.
        drop(held);
        Ok(Recorded {
            bytes: total,
            body: inspection.body,
            usage: inspection.usage,
            http,
            reservation: parsed,
        })
    }
}

/// A body ready to store. Keep `reservation` until the event is written.
pub(crate) struct Recorded {
    pub body: Value,
    /// The body's size on the wire.
    pub bytes: u64,
    pub usage: Option<TokenUsage>,
    pub http: HttpMetadata,
    pub reservation: Reservation,
}

impl Recorded {
    fn bare(body: Value, http: HttpMetadata, bytes: u64) -> Self {
        Self {
            body,
            bytes,
            usage: None,
            http,
            reservation: Reservation::default(),
        }
    }
}

/// Inspect `bytes` after reserving budget for decoding and parsing them;
/// `held` is what the caller already holds for the wire bytes. Compressed
/// bodies first reserve for a modest expansion and grow only if needed.
/// Returns the inspection and the reservation covering the parsed value, which
/// the caller keeps until the value is stored. If the budget stays full until
/// `deadline`, the result is an uninspected placeholder.
pub(crate) async fn inspect_within(
    bytes: Bytes,
    http: &HttpMetadata,
    provider: Option<Provider>,
    budget: &Budget,
    held: u64,
    deadline: Instant,
) -> Result<(Inspection, Reservation), Error> {
    let wire = bytes.len() as u64;
    let encoded = encoded(http);
    let mut allowance = if encoded {
        budget::first_allowance(wire, DECODED_LIMIT)
    } else {
        0
    };
    let mut reservation = Reservation::default();
    loop {
        let wanted = budget::inspection_estimate(wire, allowance, encoded);
        let extra = wanted.saturating_sub(reservation.bytes());
        let total_held = held + reservation.bytes();
        match budget.reserve_until(extra, total_held, deadline).await {
            Some(more) => reservation.merge(more),
            None => {
                budget.note_omitted_budget();
                let placeholder = Inspection::opaque(Omission::Budget.placeholder(wire));
                return Ok((placeholder, Reservation::default()));
            }
        }
        let limit = if encoded { allowance } else { DECODED_LIMIT };
        let (bytes_back, http_copy) = (bytes.clone(), http.clone());
        let inspection =
            tokio::task::spawn_blocking(move || inspect(&bytes_back, &http_copy, provider, limit))
                .await?;
        if inspection.over_limit && allowance < DECODED_LIMIT {
            allowance = DECODED_LIMIT;
            continue;
        }
        return Ok((inspection, reservation));
    }
}

fn encoded(http: &HttpMetadata) -> bool {
    http.content_encoding.as_deref().is_some_and(|names| {
        names
            .split(',')
            .any(|n| !matches!(n.trim().to_ascii_lowercase().as_str(), "" | "identity"))
    })
}

/// What the recorder made of a body. `body` is only for display; safety
/// decisions use `json`, which is true only when the decoded bytes parsed as
/// JSON. A placeholder or base64 body never counts as inspected.
pub(super) struct Inspection {
    pub body: Value,
    pub usage: Option<TokenUsage>,
    pub json: bool,
    /// Decoding stopped at the limit it was given.
    pub over_limit: bool,
}

impl Inspection {
    fn opaque(body: Value) -> Self {
        Self {
            body,
            usage: None,
            json: false,
            over_limit: false,
        }
    }
}

/// Decode and parse a body, stopping decoding at `decoded_limit` bytes.
pub(super) fn inspect(
    bytes: &[u8],
    http: &HttpMetadata,
    provider: Option<Provider>,
    decoded_limit: u64,
) -> Inspection {
    let wire = bytes.len() as u64;
    let decoded = match decode(bytes, http.content_encoding.as_deref(), decoded_limit) {
        Ok(decoded) => decoded,
        Err(Undecoded::Raw) => return Inspection::opaque(binary(bytes)),
        Err(Undecoded::TooLarge) => {
            let reason = "decoded body exceeds the 64 MiB recording limit";
            let mut placeholder = Inspection::opaque(json!({"omitted": reason, "bytes": wire}));
            placeholder.over_limit = true;
            return placeholder;
        }
    };
    let sse = http
        .content_type
        .as_deref()
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream"))
        || (http.content_type.is_none()
            && provider.is_some()
            && (decoded.starts_with(b"event: ") || decoded.starts_with(b"data: ")));
    if !sse && let Ok(body) = serde_json::from_slice(&decoded) {
        let usage = provider.and_then(|p| usage::from_json(p, &body));
        return Inspection {
            body,
            usage,
            json: true,
            over_limit: false,
        };
    }
    match std::str::from_utf8(&decoded) {
        Ok(text) => {
            let usage = provider
                .filter(|_| sse)
                .and_then(|p| usage::from_sse(p, text));
            Inspection {
                body: Value::String(text.to_owned()),
                usage,
                json: false,
                over_limit: false,
            }
        }
        Err(_) => Inspection::opaque(binary(&decoded)),
    }
}

fn binary(bytes: &[u8]) -> Value {
    json!({"encoding": "base64", "data": STANDARD.encode(bytes)})
}

/// Decoded recording copies stop here, so a small compressed body cannot
/// expand into an unbounded allocation. Forwarded traffic is never decoded.
pub(crate) const DECODED_LIMIT: u64 = 64 * 1024 * 1024;
const MAX_ENCODINGS: usize = 3;

enum Undecoded {
    /// Unknown, stacked too deep, or corrupt: keep the original wire bytes.
    Raw,
    TooLarge,
}

// Decode only the recording copy. On unknown or incomplete encodings retain
// the original wire bytes (also useful for inspecting interrupted streams).
fn decode<'a>(
    raw: &'a [u8],
    encoding: Option<&str>,
    limit: u64,
) -> Result<Cow<'a, [u8]>, Undecoded> {
    let mut decoded: Option<Vec<u8>> = None;
    let names: Vec<&str> = encoding.unwrap_or("").split(',').collect();
    if names.len() > MAX_ENCODINGS {
        return Err(Undecoded::Raw);
    }
    for name in names.into_iter().rev() {
        let src = Cursor::new(decoded.as_deref().unwrap_or(raw));
        let reader: Box<dyn Read> = match name.trim().to_ascii_lowercase().as_str() {
            "" | "identity" => continue,
            "gzip" | "x-gzip" => Box::new(flate2::read::MultiGzDecoder::new(src)),
            "deflate" => Box::new(flate2::read::ZlibDecoder::new(src)),
            "br" => Box::new(brotli::Decompressor::new(src, 8192)),
            "zstd" => match zstd::Decoder::new(src) {
                Ok(decoder) => Box::new(decoder),
                Err(_) => return Err(Undecoded::Raw),
            },
            _ => return Err(Undecoded::Raw),
        };
        let mut out = Vec::new();
        let result = reader.take(limit + 1).read_to_end(&mut out);
        if result.is_err() {
            return Err(Undecoded::Raw);
        }
        if out.len() as u64 > limit {
            return Err(Undecoded::TooLarge);
        }
        decoded = Some(out);
    }
    Ok(decoded.map_or(Cow::Borrowed(raw), Cow::Owned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    fn roomy() -> Budget {
        Budget::new(budget::DEFAULT_MEMORY_BUDGET)
    }

    fn http(encoding: Option<&str>) -> HttpMetadata {
        HttpMetadata {
            method: "POST".into(),
            path_and_query: "/".into(),
            content_type: Some("application/json".into()),
            content_encoding: encoding.map(Into::into),
            complete: true,
        }
    }

    #[test]
    fn decompression_bombs_record_only_their_wire_size() {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&vec![b'0'; (DECODED_LIMIT + 1) as usize])
            .unwrap();
        let wire = gz.finish().unwrap();
        let bytes = wire.len() as u64;
        assert!(bytes < 1024 * 1024);
        let bomb = inspect(&wire, &http(Some("gzip")), None, DECODED_LIMIT);
        assert_eq!(bomb.body["bytes"], bytes);
        assert!(bomb.body["omitted"].as_str().unwrap().contains("decoded"));
        assert!(bomb.usage.is_none() && !bomb.json);
        // Encodings stacked deeper than the limit are kept raw, not decoded.
        let deep = inspect(
            b"{}",
            &http(Some("gzip, gzip, gzip, gzip")),
            None,
            DECODED_LIMIT,
        );
        assert_eq!(deep.body["encoding"], "base64");
        assert!(!deep.json);
        // A JSON body that merely looks like a placeholder still counts as JSON.
        let lookalike = inspect(
            br#"{"omitted":"x","bytes":1}"#,
            &http(None),
            None,
            DECODED_LIMIT,
        );
        assert!(lookalike.json);
    }

    #[tokio::test]
    async fn a_recorder_that_falls_behind_drops_the_copy_not_the_traffic() {
        let chunk = Bytes::from(vec![b'a'; 1024 * 1024]);
        let count = (QUEUE_LIMIT / chunk.len() as u64) as usize + 4;
        let input = (0..count).map(|_| Ok::<_, std::io::Error>(chunk.clone()));
        let (stream, capture) = tee(stream::iter(input), None, roomy());
        // Forward everything before the recorder reads a single frame.
        let forwarded: Vec<_> = stream.collect().await;
        assert_eq!(forwarded.len(), count);
        assert!(capture.counters.queued.load(Ordering::Relaxed) <= QUEUE_LIMIT);
        let (body, _, http) = capture.finish(http(None), None, &roomy()).await.unwrap();
        assert_eq!(body["bytes"], (count * chunk.len()) as u64);
        assert!(body["omitted"].as_str().unwrap().contains("fell behind"));
        assert!(http.complete);
    }

    #[tokio::test]
    async fn spooled_capture_preserves_every_chunk_and_the_tail() {
        let prefix = vec![b'a'; 1024 * 1024];
        let input = [Bytes::from(prefix.clone()), Bytes::from_static(b"end")];
        let budget = roomy();
        let (stream, capture) = tee(
            stream::iter(input.map(Ok::<_, std::io::Error>)),
            None,
            budget.clone(),
        );
        let http = HttpMetadata {
            method: "GET".into(),
            path_and_query: "/".into(),
            content_type: Some("text/plain".into()),
            content_encoding: None,
            complete: false,
        };
        let (_, result) = tokio::join!(
            stream.collect::<Vec<_>>(),
            capture.finish(http, None, &budget)
        );
        let (body, _, http) = result.unwrap();
        let text = body.as_str().unwrap();
        assert_eq!(text.as_bytes(), [prefix.as_slice(), b"end"].concat());
        assert!(http.complete);
        assert_eq!(budget.stats().reserved_bytes, 0);
    }

    #[tokio::test]
    async fn spooled_capture_requires_room_for_the_full_buffer_and_pending_tail() {
        let budget = Budget::new(128);
        let mut spool = tempfile::tempfile().unwrap();
        spool.write_all(&[b'a'; 80]).unwrap();
        let capture = Collected {
            spool: Some(spool),
            pending: vec![b'b'; 40],
            pending_reservation: budget.try_reserve(40).unwrap(),
            total: 120,
            end: true,
            failed: false,
            omission: None,
            expected: None,
        };

        // The 120-byte output and the 40-byte tail overlap. Although the
        // wire body fits, the actual allocation cannot fit in this budget.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            capture.record(http(None), None, &budget),
        )
        .await
        .expect("an impossible reservation must not wait")
        .unwrap();
        assert!(
            result.body["omitted"]
                .as_str()
                .unwrap()
                .contains("memory budget")
        );
        assert_eq!(result.body["bytes"], 120);
        assert_eq!(budget.stats().omitted_for_budget, 1);
        assert_eq!(budget.stats().reserved_bytes, 0);
    }

    #[tokio::test]
    async fn a_full_budget_drops_the_copy_not_the_traffic_and_frees_everything() {
        let budget = Budget::new(4 * 1024 * 1024);
        let chunk = Bytes::from(vec![b'b'; 1024 * 1024]);
        let input = (0..8).map(|_| Ok::<_, std::io::Error>(chunk.clone()));
        let (stream, capture) = tee(stream::iter(input), None, budget.clone());
        let forwarded: Vec<_> = stream.collect().await;
        assert_eq!(forwarded.len(), 8);
        // Queued chunks hold their budget until the recorder has them.
        assert_eq!(budget.stats().reserved_bytes, 4 * 1024 * 1024);
        let (body, _, http) = capture.finish(http(None), None, &budget).await.unwrap();
        assert!(body["omitted"].as_str().unwrap().contains("memory budget"));
        assert_eq!(body["bytes"], 8 * 1024 * 1024);
        assert!(http.complete);
        let stats = budget.stats();
        assert_eq!(stats.reserved_bytes, 0);
        assert_eq!(stats.omitted_for_budget, 1);
    }

    #[tokio::test]
    async fn compressed_bodies_reserve_more_only_when_they_expand() {
        let budget = roomy();
        let plain = format!("{{\"pad\":\"{}\"}}", "x".repeat(4 * 1024 * 1024));
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gz.write_all(plain.as_bytes()).unwrap();
        let wire = Bytes::from(gz.finish().unwrap());
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        let (inspection, held) =
            inspect_within(wire, &http(Some("gzip")), None, &budget, 0, deadline)
                .await
                .unwrap();
        // The first guess (10x wire) was too small; the retry decoded it fully.
        assert!(inspection.json);
        assert!(held.bytes() >= DECODED_LIMIT);
        drop(held);
        assert_eq!(budget.stats().reserved_bytes, 0);
        // With no room at all, the body is an uninspected placeholder.
        let tiny = Budget::new(1024);
        let _all = tiny.try_reserve(1024).unwrap();
        let soon = Instant::now() + std::time::Duration::from_millis(20);
        let (starved, _) =
            inspect_within(Bytes::from_static(b"{}"), &http(None), None, &tiny, 0, soon)
                .await
                .unwrap();
        assert!(!starved.json);
        assert_eq!(tiny.stats().omitted_for_budget, 1);
    }
}

#[cfg(test)]
mod codex_tests {
    use super::*;

    #[test]
    fn detects_codex_sse_when_the_content_type_is_missing() {
        let metadata = HttpMetadata {
            method: "POST".into(),
            path_and_query: "/responses".into(),
            content_type: None,
            content_encoding: None,
            complete: true,
        };
        let wire = b"event: response.completed\ndata: {\"response\":{\"model\":\"gpt-6.1-terra\",\"service_tier\":\"default\",\"usage\":{\"input_tokens\":1000,\"input_tokens_details\":{\"cached_tokens\":200},\"output_tokens\":100}}}\n\n";
        let response = inspect(wire, &metadata, Some(Provider::Codex), DECODED_LIMIT);
        let usage = response.usage.unwrap();
        assert_eq!(usage.input_tokens, 1000);
        assert_eq!(usage.output_tokens, 100);
        assert_eq!(usage.cache_read_tokens, Some(200));
        assert_eq!(usage.cost_usd_micros, Some(1310));
    }

    #[test]
    fn codex_estimates_only_known_prices_and_standard_tier() {
        for (model, tier, cached, expected) in [
            ("gpt-6.1-terra", "default", Some(200), Some(1310)),
            ("gpt-6.1-terra", "priority", Some(200), None),
            ("unknown", "default", Some(200), None),
            ("gpt-6.1-terra", "default", None, None),
        ] {
            let response = serde_json::json!({
                "response": {
                    "model": model, "service_tier": tier,
                    "usage": {"input_tokens": 1000, "output_tokens": 100,
                              "input_tokens_details": {"cached_tokens": cached}}
                }
            });
            let usage = usage::from_json(Provider::Codex, &response).unwrap();
            assert_eq!(usage.cost_usd_micros, expected);
        }
    }
}
