use std::{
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
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::{Error, Provider, usage};

enum Frame {
    Data(Bytes),
    /// The recorder fell behind by more than `QUEUE_LIMIT`; no more data follows.
    Overflow,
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
/// waits on the recorder, and at most `QUEUE_LIMIT` bytes wait in the queue.
/// Dropping the HTTP body also drops the upstream stream.
pub(crate) fn tee<S, E>(
    source: S,
    expected: Option<u64>,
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
                        if shared.queued.load(Ordering::Acquire) + len > QUEUE_LIMIT {
                            overflowed = true;
                            let _ = tx.send(Frame::Overflow);
                        } else {
                            shared.queued.fetch_add(len, Ordering::AcqRel);
                            let _ = tx.send(Frame::Data(bytes.clone()));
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

/// A fully received recording copy, spilled to disk past 1 MiB.
pub(crate) struct Collected {
    spool: Option<File>,
    pending: Vec<u8>,
    total: u64,
    end: bool,
    failed: bool,
    overflowed: bool,
    expected: Option<u64>,
}

impl Capture {
    /// Drain the copy as it arrives. This never waits for a recording permit, so
    /// queued frames stay small however many exchanges are finishing.
    pub(crate) async fn collect(mut self) -> Result<Collected, Error> {
        let mut out = Collected {
            spool: None,
            pending: Vec::new(),
            total: 0,
            end: false,
            failed: false,
            overflowed: false,
            expected: self.expected,
        };
        while let Some(frame) = self.frames.recv().await {
            match frame {
                Frame::Overflow => {
                    out.overflowed = true;
                    out.pending = Vec::new();
                    out.spool = None;
                }
                Frame::Data(_) if out.overflowed => {}
                Frame::Data(chunk) => {
                    self.counters
                        .queued
                        .fetch_sub(chunk.len() as u64, Ordering::AcqRel);
                    out.total += chunk.len() as u64;
                    if out.total > RECORD_LIMIT {
                        // Past the limit only the size is recorded. Release the copy.
                        out.pending = Vec::new();
                        out.spool = None;
                        continue;
                    }
                    out.pending.extend_from_slice(&chunk);
                    if out.pending.len() >= 1024 * 1024 {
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
    ) -> Result<(Value, Option<TokenUsage>, HttpMetadata), Error> {
        self.collect().await?.record(http, provider).await
    }
}

impl Collected {
    /// Load, decode, and parse the copy. This holds the whole body in memory
    /// several times over, so callers limit how many run at once.
    pub(crate) async fn record(
        self,
        mut http: HttpMetadata,
        provider: Option<Provider>,
    ) -> Result<(Value, Option<TokenUsage>, HttpMetadata), Error> {
        tokio::task::spawn_blocking(move || {
            // Hyper may stop polling after Content-Length bytes, without an EOF poll.
            http.complete = !self.failed && self.expected.map_or(self.end, |len| len == self.total);
            if self.overflowed {
                let reason = "recorder fell behind the stream; body not recorded";
                return Ok((json!({"omitted": reason, "bytes": self.total}), None, http));
            }
            if self.total > RECORD_LIMIT {
                return Ok((omitted(self.total), None, http));
            }
            let bytes = match self.spool {
                None => self.pending,
                Some(mut file) => {
                    file.rewind()?;
                    let mut bytes = Vec::with_capacity(self.total as usize);
                    file.read_to_end(&mut bytes)?;
                    bytes.extend(self.pending);
                    bytes
                }
            };
            let inspected = inspect(bytes, &http, provider);
            Ok((inspected.body, inspected.usage, http))
        })
        .await?
    }
}

/// What the recorder made of a body. `body` is only for display; safety
/// decisions use `json`, which is true only when the decoded bytes parsed as
/// JSON. A placeholder or base64 body never counts as inspected.
pub(super) struct Inspection {
    pub body: Value,
    pub usage: Option<TokenUsage>,
    pub json: bool,
}

impl Inspection {
    fn opaque(body: Value) -> Self {
        Self {
            body,
            usage: None,
            json: false,
        }
    }
}

pub(super) fn inspect(
    bytes: Vec<u8>,
    http: &HttpMetadata,
    provider: Option<Provider>,
) -> Inspection {
    let wire = bytes.len() as u64;
    let bytes = match decode(bytes, http.content_encoding.as_deref()) {
        Ok(bytes) => bytes,
        Err(Undecoded::Raw(raw)) => return Inspection::opaque(binary(&raw)),
        Err(Undecoded::TooLarge) => {
            let reason = "decoded body exceeds the 64 MiB recording limit";
            return Inspection::opaque(json!({"omitted": reason, "bytes": wire}));
        }
    };
    let sse = http
        .content_type
        .as_deref()
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream"));
    if !sse && let Ok(body) = serde_json::from_slice(&bytes) {
        let usage = provider.and_then(|p| usage::from_json(p, &body));
        return Inspection {
            body,
            usage,
            json: true,
        };
    }
    match String::from_utf8(bytes) {
        Ok(text) => {
            let usage = provider
                .filter(|_| sse)
                .and_then(|p| usage::from_sse(p, &text));
            Inspection {
                body: Value::String(text),
                usage,
                json: false,
            }
        }
        Err(err) => Inspection::opaque(binary(err.as_bytes())),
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
    Raw(Vec<u8>),
    TooLarge,
}

// Decode only the recording copy. On unknown or incomplete encodings retain
// the original wire bytes (also useful for inspecting interrupted streams).
fn decode(raw: Vec<u8>, encoding: Option<&str>) -> Result<Vec<u8>, Undecoded> {
    let mut decoded: Option<Vec<u8>> = None;
    let names: Vec<&str> = encoding.unwrap_or("").split(',').collect();
    if names.len() > MAX_ENCODINGS {
        return Err(Undecoded::Raw(raw));
    }
    for name in names.into_iter().rev() {
        let src = Cursor::new(decoded.as_deref().unwrap_or(&raw));
        let reader: Box<dyn Read> = match name.trim().to_ascii_lowercase().as_str() {
            "" | "identity" => continue,
            "gzip" | "x-gzip" => Box::new(flate2::read::MultiGzDecoder::new(src)),
            "deflate" => Box::new(flate2::read::ZlibDecoder::new(src)),
            "br" => Box::new(brotli::Decompressor::new(src, 8192)),
            "zstd" => match zstd::Decoder::new(src) {
                Ok(decoder) => Box::new(decoder),
                Err(_) => return Err(Undecoded::Raw(raw)),
            },
            _ => return Err(Undecoded::Raw(raw)),
        };
        let mut out = Vec::new();
        let result = reader.take(DECODED_LIMIT + 1).read_to_end(&mut out);
        if result.is_err() {
            return Err(Undecoded::Raw(raw));
        }
        if out.len() as u64 > DECODED_LIMIT {
            return Err(Undecoded::TooLarge);
        }
        decoded = Some(out);
    }
    Ok(decoded.unwrap_or(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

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
        let bomb = inspect(wire, &http(Some("gzip")), None);
        assert_eq!(bomb.body["bytes"], bytes);
        assert!(bomb.body["omitted"].as_str().unwrap().contains("decoded"));
        assert!(bomb.usage.is_none() && !bomb.json);
        // Encodings stacked deeper than the limit are kept raw, not decoded.
        let deep = inspect(b"{}".to_vec(), &http(Some("gzip, gzip, gzip, gzip")), None);
        assert_eq!(deep.body["encoding"], "base64");
        assert!(!deep.json);
        // A JSON body that merely looks like a placeholder still counts as JSON.
        let lookalike = inspect(br#"{"omitted":"x","bytes":1}"#.to_vec(), &http(None), None);
        assert!(lookalike.json);
    }

    #[tokio::test]
    async fn a_recorder_that_falls_behind_drops_the_copy_not_the_traffic() {
        let chunk = Bytes::from(vec![b'a'; 1024 * 1024]);
        let count = (QUEUE_LIMIT / chunk.len() as u64) as usize + 4;
        let input = (0..count).map(|_| Ok::<_, std::io::Error>(chunk.clone()));
        let (stream, capture) = tee(stream::iter(input), None);
        // Forward everything before the recorder reads a single frame.
        let forwarded: Vec<_> = stream.collect().await;
        assert_eq!(forwarded.len(), count);
        assert!(capture.counters.queued.load(Ordering::Relaxed) <= QUEUE_LIMIT);
        let (body, _, http) = capture.finish(http(None), None).await.unwrap();
        assert_eq!(body["bytes"], (count * chunk.len()) as u64);
        assert!(body["omitted"].as_str().unwrap().contains("fell behind"));
        assert!(http.complete);
    }

    #[tokio::test]
    async fn spooled_capture_preserves_every_chunk_and_the_tail() {
        let prefix = vec![b'a'; 1024 * 1024];
        let input = [Bytes::from(prefix.clone()), Bytes::from_static(b"end")];
        let (stream, capture) = tee(stream::iter(input.map(Ok::<_, std::io::Error>)), None);
        let http = HttpMetadata {
            method: "GET".into(),
            path_and_query: "/".into(),
            content_type: Some("text/plain".into()),
            content_encoding: None,
            complete: false,
        };
        let (_, result) = tokio::join!(stream.collect::<Vec<_>>(), capture.finish(http, None));
        let (body, _, http) = result.unwrap();
        let text = body.as_str().unwrap();
        assert_eq!(text.as_bytes(), [prefix.as_slice(), b"end"].concat());
        assert!(http.complete);
    }
}
