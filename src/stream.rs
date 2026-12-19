use std::time::Duration;

use bytes::{Buf, Bytes};
use reqwest::{Method, Response, header};
use tokio::time::timeout;

use crate::{ApiError, Client, Error, Message, Result, client::checked};

const MAX_FRAME: usize = 64 * 1024;

/// Pull-based SSE subscription. Drop it to release the connection.
/// No background task reads ahead or reconnects on your behalf.
pub struct InboxStream {
    response: Option<Response>,
    idle: Duration,
    chunk: Bytes,
    decoder: Decoder,
}

impl InboxStream {
    pub(crate) async fn open(client: &Client, domain: &str, inbox: &str) -> Result<Self> {
        let path = ["domains", domain, "stream", inbox];
        let path = if inbox == "*" { &path[..3] } else { &path[..] };
        let request = client
            .request(Method::GET, path)?
            .header(header::ACCEPT, "text/event-stream");
        // Bound the handshake without imposing a total lifetime on the subscription.
        let response = timeout(client.timeout, async {
            checked(request.send().await?).await
        })
        .await
        .map_err(|_| Error::StreamTimeout)??;
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap_or("");
        if !mime.trim().eq_ignore_ascii_case("text/event-stream") {
            return Err(Error::Protocol("expected text/event-stream"));
        }
        Ok(Self {
            response: Some(response),
            idle: client.timeout,
            chunk: Bytes::new(),
            decoder: Decoder::default(),
        })
    }

    /// Each error terminates this subscription, including a server reconnect directive.
    pub async fn next_message(&mut self) -> Result<Message> {
        let response = self.response.as_mut().ok_or(Error::Disconnected)?;
        let result = async {
            loop {
                if let Some(message) = self.decoder.consume(&mut self.chunk)? {
                    return Ok(message);
                }
                self.chunk = timeout(self.idle, response.chunk())
                    .await
                    .map_err(|_| Error::StreamTimeout)??
                    .ok_or(Error::Disconnected)?;
            }
        }
        .await;
        if result.is_err() {
            self.response = None;
        }
        result
    }
}

#[derive(Default)]
struct Decoder {
    frame: Vec<u8>,
    line_start: usize,
}

impl Decoder {
    // LF and CRLF delimiters, UTF-8 characters and JSON values can cross HTTP chunks.
    fn consume(&mut self, chunk: &mut Bytes) -> Result<Option<Message>> {
        while !chunk.is_empty() {
            let newline = chunk.iter().position(|&b| b == b'\n');
            let len = newline.map_or(chunk.len(), |i| i + 1);
            if len > MAX_FRAME - self.frame.len() {
                return Err(Error::Protocol("SSE frame exceeded 64 KiB"));
            }
            self.frame.extend_from_slice(&chunk[..len]);
            chunk.advance(len);
            if newline.is_none() {
                break;
            }

            if matches!(&self.frame[self.line_start..], b"\n" | b"\r\n") {
                let message = decode(&self.frame)?;
                self.frame.clear();
                self.line_start = 0;
                if message.is_some() {
                    return Ok(message);
                }
            } else {
                self.line_start = self.frame.len();
            }
        }
        Ok(None)
    }
}

fn decode(frame: &[u8]) -> Result<Option<Message>> {
    let frame = std::str::from_utf8(frame).map_err(|_| Error::Protocol("invalid SSE encoding"))?;
    let mut event = "message";
    let mut data = String::new();
    for line in frame.lines() {
        let (name, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match name {
            "event" => event = value,
            "data" => {
                data.push_str(value);
                data.push('\n');
            }
            _ => {}
        }
    }
    if data.is_empty() {
        return Ok(None);
    }
    match event {
        "message" | "" => {
            let message: Message = serde_json::from_str(&data)?;
            if message.id.is_empty() {
                return Err(Error::Protocol("empty message ID"));
            }
            Ok(Some(message))
        }
        "error" | "quota_exceeded" | "reconnect" => {
            let error = ApiError::from_payload(200, serde_json::from_str(&data)?, Some(event));
            Err(Error::Api(Box::new(error)))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_and_crlf_split_at_every_byte() -> Result<()> {
        let frame = ": ping\r\n\r\nevent: message\r\ndata: {\"id\":\"m\",\r\ndata: \"subject\":\"你好\"}\r\n\r\n";
        let mut decoder = Decoder::default();
        let mut subjects = Vec::new();
        for byte in frame.as_bytes().chunks(1) {
            if let Some(message) = decoder.consume(&mut Bytes::copy_from_slice(byte))? {
                subjects.push(message.subject);
            }
        }
        assert_eq!(subjects, [Some("你好".into())]);
        Ok(())
    }

    #[test]
    fn rejects_oversized_partial_line() {
        let mut decoder = Decoder::default();
        let mut bytes = Bytes::from(vec![b'a'; MAX_FRAME + 1]);
        assert!(matches!(
            decoder.consume(&mut bytes),
            Err(Error::Protocol(_))
        ));
    }
}
