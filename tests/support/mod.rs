use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, Uri},
    response::{IntoResponse, Response},
};
use mailtd::{Client, Options};
use serde_json::Value;
use tokio::{net::TcpListener, task::JoinHandle};

/// Real loopback HTTP connections exercise URL encoding, headers and streaming.
pub struct Server {
    pub client: Client,
    pub base: String,
    received: Arc<Mutex<VecDeque<Request>>>,
    worker: JoinHandle<()>,
}

pub struct Request {
    pub headers: HeaderMap,
    pub body: Bytes,
    method: Method,
    uri: Uri,
}

impl Request {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("expected JSON request")
    }
}

pub fn json(data: Value) -> Response {
    axum::Json(data).into_response()
}

impl Server {
    pub async fn new(replies: Vec<Response>) -> Self {
        let mut replies = replies.into_iter();
        Self::respond(move |_| replies.next().expect("unexpected request")).await
    }

    pub async fn respond(handler: impl FnMut(&Request) -> Response + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listen on loopback");
        let base = format!("http://{}/gateway", listener.local_addr().unwrap());
        let received = Arc::new(Mutex::new(VecDeque::new()));
        let requests = received.clone();
        let handler = Arc::new(Mutex::new(handler));
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let request = Request {
                    method,
                    uri,
                    headers,
                    body,
                };
                let reply = handler.lock().unwrap()(&request);
                requests.lock().unwrap().push_back(request);
                async move { reply }
            },
        );
        let worker = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::with_options(
            "td_test",
            Options {
                base_url: base.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        Self {
            client,
            base,
            received,
            worker,
        }
    }

    pub fn take(&self, method: &str, path: &str) -> Request {
        self.take_with_auth(method, path, Some("Bearer td_test"))
    }

    pub fn take_with_auth(&self, method: &str, path: &str, auth: Option<&str>) -> Request {
        let request = self
            .received
            .lock()
            .unwrap()
            .pop_front()
            .expect("missing request");
        assert_eq!(request.method, method);
        assert_eq!(request.uri.to_string(), format!("/gateway/api/v2{path}"));
        assert_eq!(
            request
                .headers
                .get("authorization")
                .map(|v| v.to_str().unwrap()),
            auth
        );
        assert_eq!(
            request.headers["user-agent"],
            concat!("mailtd-rust/", env!("CARGO_PKG_VERSION"))
        );
        request
    }

    pub fn count(&self) -> usize {
        self.received.lock().unwrap().len()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
