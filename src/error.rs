use std::time::{Duration, SystemTime};

use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    #[error("mailbox generation failed: {0}")]
    Generation(&'static str),
    #[error(transparent)]
    Api(Box<ApiError>),
    #[error("HTTP request failed: {0}")]
    Http(#[source] reqwest::Error),
    #[error("invalid Mail.td response: {0}")]
    Protocol(&'static str),
    #[error("invalid JSON response: {0}")]
    Json(#[from] serde_json::Error),
    #[error("event stream timed out")]
    StreamTimeout,
    #[error("event stream closed by server")]
    Disconnected,
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

/// A rejected HTTP request or a terminal event on an established SSE connection.
#[derive(Debug, Error)]
#[error("Mail.td HTTP {status} ({code}): {message}")]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub request_id: Option<String>,
    pub details: Value,
    pub retry_after: Option<Duration>,
}

impl ApiError {
    pub(crate) fn from_payload(status: u16, mut data: Value, event: Option<&str>) -> Self {
        let code = data["error"]
            .as_str()
            .or_else(|| data["code"].as_str())
            .or(event)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("http_{status}"));
        let message = data["message"]
            .as_str()
            .unwrap_or("request failed")
            .to_owned();
        let request_id = data["request_id"].as_str().map(str::to_owned);
        let details = if event.is_some() {
            data
        } else {
            data.get_mut("details").map(Value::take).unwrap_or_default()
        };
        Self {
            status,
            code,
            message,
            request_id,
            details,
            retry_after: None,
        }
    }

    pub(crate) async fn http(response: reqwest::Response) -> Result<Self> {
        let status = response.status().as_u16();
        let headers = response.headers();
        let retry_after = delay(headers);
        let request_id = headers
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        // Proxies can return HTML. Preserve the HTTP status without echoing the page.
        let data = serde_json::from_slice(&response.bytes().await?).unwrap_or(Value::Null);
        let mut error = Self::from_payload(status, data, None);
        error.retry_after = retry_after;
        error.request_id = error.request_id.or(request_id);
        Ok(error)
    }
}

fn delay(headers: &HeaderMap) -> Option<Duration> {
    let hint = headers
        .get(RETRY_AFTER)
        .or_else(|| headers.get("ratelimit-reset"))?
        .to_str()
        .ok()?;
    if let Ok(seconds) = hint.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let deadline = httpdate::parse_http_date(hint).ok()?;
    Some(
        deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default(),
    )
}
