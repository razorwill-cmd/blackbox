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

impl Capture {
    pub(crate) async fn finish(
        mut self,
        mut http: HttpMetadata,
        provider: Option<Provider>,
    ) -> Result<(Value, Option<TokenUsage>, HttpMetadata), Error> {
        let mut pending = Vec::new();
        let mut spool: Option<File> = None;
        let mut end = false;
        let mut failed = false;
        while let Some(frame) = self.frames.recv().await {
            match frame {
                Frame::Data(chunk) => {
                    pending.extend_from_slice(&chunk);
                    if pending.len() >= 1024 * 1024 {
                        let batch = std::mem::take(&mut pending);
                        spool = Some(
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
                    end = true;
                    break;
                }
                Frame::Failed => {
                    failed = true;
                    break;
                }
            }
        }
        // Hyper may stop polling after Content-Length bytes, without an EOF poll.
        tokio::task::spawn_blocking(move || {
            let bytes = match spool {
                None => pending,
                Some(mut file) => {
                    file.rewind()?;
                    let mut bytes = Vec::new();
                    file.read_to_end(&mut bytes)?;
                    bytes.extend(pending);
                    bytes
                }
            };
            http.complete = !failed && self.expected.map_or(end, |len| len == bytes.len() as u64);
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
