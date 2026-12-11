use std::{
    fs::File,
    io::{Cursor, Read, Seek, Write},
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
    End,
    Failed,
}

pub(crate) struct Capture {
    frames: UnboundedReceiver<Frame>,
    expected: Option<u64>,
}

/// Only the HTTP consumer polls the source. Enqueueing a refcounted copy never
/// waits on the recorder. Dropping the HTTP body also drops the upstream stream.
pub(crate) fn tee<S, E>(
    source: S,
    expected: Option<u64>,
) -> (impl Stream<Item = Result<Bytes, E>>, Capture)
where
    S: Stream<Item = Result<Bytes, E>>,
{
    let (tx, frames) = unbounded_channel();
    let forward = async_stream::stream! {
        pin_mut!(source);
        while let Some(item) = source.next().await {
            match item {
                Ok(bytes) => {
                    let _ = tx.send(Frame::Data(bytes.clone()));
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
    (forward, Capture { frames, expected })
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
            expected: self.expected,
        };
        while let Some(frame) = self.frames.recv().await {
            match frame {
                Frame::Data(chunk) => {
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
            let (body, usage) = inspect(bytes, &http, provider);
            Ok((body, usage, http))
        })
        .await?
    }
}

pub(super) fn inspect(
    bytes: Vec<u8>,
    http: &HttpMetadata,
    provider: Option<Provider>,
) -> (Value, Option<TokenUsage>) {
    let bytes = match decode(bytes, http.content_encoding.as_deref()) {
        Ok(bytes) => bytes,
        Err(raw) => return (binary(&raw), None),
    };
    let sse = http
        .content_type
        .as_deref()
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream"));
    if !sse && let Ok(body) = serde_json::from_slice(&bytes) {
        let usage = provider.and_then(|p| usage::from_json(p, &body));
        return (body, usage);
    }
    match String::from_utf8(bytes) {
        Ok(text) => {
            let usage = provider
                .filter(|_| sse)
                .and_then(|p| usage::from_sse(p, &text));
            (Value::String(text), usage)
        }
        Err(err) => (binary(err.as_bytes()), None),
    }
}

fn binary(bytes: &[u8]) -> Value {
    json!({"encoding": "base64", "data": STANDARD.encode(bytes)})
}

// Decode only the recording copy. On unknown or incomplete encodings retain
// the original wire bytes (also useful for inspecting interrupted streams).
fn decode(raw: Vec<u8>, encoding: Option<&str>) -> Result<Vec<u8>, Vec<u8>> {
    let mut decoded: Option<Vec<u8>> = None;
    for name in encoding.unwrap_or("").split(',').rev() {
        let src = Cursor::new(decoded.as_deref().unwrap_or(&raw));
        let mut reader: Box<dyn Read> = match name.trim().to_ascii_lowercase().as_str() {
            "" | "identity" => continue,
            "gzip" | "x-gzip" => Box::new(flate2::read::MultiGzDecoder::new(src)),
            "deflate" => Box::new(flate2::read::ZlibDecoder::new(src)),
            "br" => Box::new(brotli::Decompressor::new(src, 8192)),
            "zstd" => match zstd::Decoder::new(src) {
                Ok(decoder) => Box::new(decoder),
                Err(_) => return Err(raw),
            },
            _ => return Err(raw),
        };
        let mut out = Vec::new();
        let result = reader.read_to_end(&mut out);
        drop(reader);
        if result.is_err() {
            return Err(raw);
        }
        decoded = Some(out);
    }
    Ok(decoded.unwrap_or(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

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
