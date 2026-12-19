use std::time::Duration;

use bytes::Bytes;
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url, header};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{ApiError, CatchAll, Error, Mailboxes, Result, Tokens, Webhooks, Workspace};

/// Configuration for one credential and API origin.
#[derive(Debug, Clone)]
pub struct Options {
    /// Origin or API root, optionally under a gateway prefix.
    pub base_url: String,
    /// HTTP request deadline and SSE idle timeout.
    pub timeout: Duration,
    /// Additional attempts for read-only requests on HTTP 429 or 503.
    pub max_retries: u8,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            base_url: "https://api.mail.td/api/v2".into(),
            timeout: Duration::from_secs(30),
            max_retries: 3,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Credential {
    Guest,
    Personal,
    Other,
}

/// Clone this client to share its connection pool across tasks.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    pub(crate) timeout: Duration,
    pub(crate) credential: Credential,
    max_retries: u8,
}

impl Client {
    /// Create a client without an Authorization header.
    pub fn guest() -> Result<Self> {
        Self::guest_with_options(Options::default())
    }

    pub fn guest_with_options(options: Options) -> Result<Self> {
        Self::build(None, options)
    }

    pub fn new(token: &str) -> Result<Self> {
        Self::with_options(token, Options::default())
    }

    pub fn with_options(token: &str, options: Options) -> Result<Self> {
        if !valid_token(token) {
            return Err(Error::Invalid("supply a token without the Bearer prefix"));
        }
        Self::build(Some(token), options)
    }

    fn build(token: Option<&str>, options: Options) -> Result<Self> {
        if options.timeout.is_zero() || options.max_retries > 10 {
            return Err(Error::Invalid(
                "expected a positive timeout and at most 10 retries",
            ));
        }
        let base = api_root(&options.base_url)?;
        let mut headers = header::HeaderMap::new();
        let credential = if let Some(token) = token {
            let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| Error::Invalid("invalid API token"))?;
            auth.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, auth);
            if token.starts_with("td_") || token.starts_with("tm_pro_") {
                Credential::Personal
            } else {
                Credential::Other
            }
        } else {
            Credential::Guest
        };
        let http = reqwest::Client::builder()
            .user_agent(concat!("mailtd-rust/", env!("CARGO_PKG_VERSION")))
            .default_headers(headers)
            .connect_timeout(options.timeout.min(Duration::from_secs(10)))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            http,
            base,
            timeout: options.timeout,
            max_retries: options.max_retries,
            credential,
        })
    }

    pub fn mailboxes(&self) -> Mailboxes<'_> {
        Mailboxes(self)
    }
    pub fn catch_all(&self) -> CatchAll<'_> {
        CatchAll(self)
    }
    pub fn tokens(&self) -> Tokens<'_> {
        Tokens(self)
    }
    pub fn webhooks(&self) -> Webhooks<'_> {
        Webhooks(self)
    }
    pub fn workspace(&self) -> Workspace<'_> {
        Workspace(self)
    }

    pub(crate) fn request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder> {
        let mut url = self.base.clone();
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| Error::Invalid("invalid base URL"))?;
        for part in path {
            if part.trim().is_empty()
                || matches!(*part, "." | "..")
                || part.contains(['\n', '\r', '\t'])
            {
                return Err(Error::Invalid("invalid URL path segment"));
            }
            segments.push(part);
        }
        drop(segments);
        Ok(self.http.request(method, url))
    }

    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &[&str]) -> Result<T> {
        self.send_json(self.request(Method::GET, path)?, self.timeout, true)
            .await
    }

    pub(crate) async fn send_json<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        timeout: Duration,
        retry: bool,
    ) -> Result<T> {
        let (_, body) = self.send_json_with_status(request, timeout, retry).await?;
        Ok(body)
    }

    pub(crate) async fn send_json_with_status<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        timeout: Duration,
        retry: bool,
    ) -> Result<(StatusCode, T)> {
        let response = self
            .send(
                request
                    .header(header::ACCEPT, "application/json")
                    .timeout(timeout),
                retry,
            )
            .await?;
        Ok((
            response.status(),
            serde_json::from_slice(&response.bytes().await?)?,
        ))
    }

    pub(crate) async fn download(&self, path: &[&str], accept: &'static str) -> Result<Bytes> {
        let request = self
            .request(Method::GET, path)?
            .header(header::ACCEPT, accept)
            .timeout(self.timeout);
        let response = self.send(request, true).await?;
        if response.status() == StatusCode::NO_CONTENT {
            return Err(Error::Protocol("missing download body"));
        }
        Ok(response.bytes().await?)
    }

    pub(crate) async fn change(
        &self,
        method: Method,
        path: &[&str],
        data: Option<&Value>,
    ) -> Result<Value> {
        let request = self.request(method, path)?;
        let request = match data {
            Some(body) => request.json(body),
            None => request,
        };
        let response = self.send(request.timeout(self.timeout), false).await?;
        if response.status() == StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&response.bytes().await?)?)
    }

    async fn send(&self, builder: RequestBuilder, retry: bool) -> Result<Response> {
        let request = builder.build()?;
        // A GET with delete= can schedule a deletion before the client sees a response.
        if !retry
            || request.method() != Method::GET
            || self.max_retries == 0
            || request.url().query_pairs().any(|(key, _)| key == "delete")
        {
            return checked(self.http.execute(request).await?).await;
        }

        let mut attempt = 0;
        loop {
            let next = request
                .try_clone()
                .ok_or(Error::Protocol("non-replayable GET"))?;
            match checked(self.http.execute(next).await?).await {
                Err(Error::Api(error))
                    if matches!(error.status, 429 | 503) && attempt < self.max_retries =>
                {
                    let cap = Duration::from_secs(30);
                    let delay = error
                        .retry_after
                        .unwrap_or_else(|| Duration::from_millis(500 << attempt).min(cap));
                    if delay > cap {
                        return Err(Error::Api(error));
                    }
                    attempt += 1;
                    tokio::time::sleep(delay).await;
                }
                result => return result,
            }
        }
    }
}

pub(crate) fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic())
}

pub(crate) async fn checked(response: Response) -> Result<Response> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(Error::Api(Box::new(ApiError::http(response).await?)))
    }
}

fn api_root(input: &str) -> Result<Url> {
    let mut url = Url::parse(input.trim()).map_err(|_| Error::Invalid("invalid base URL"))?;
    if !matches!(url.scheme(), "https" | "http")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Invalid(
            "expected an HTTP(S) URL without credentials, query or fragment",
        ));
    }
    let path = url.path().trim_end_matches('/');
    let prefix = path.trim_end_matches("/api/v2");
    let prefix = if prefix == path {
        prefix.trim_end_matches("/api")
    } else {
        prefix
    };
    url.set_path(&format!("{prefix}/api/v2"));
    Ok(url)
}
