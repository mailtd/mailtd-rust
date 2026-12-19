mod support;

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mailtd::{Client, Error, InboxQuery, Options, Result};
use serde_json::json;
use std::time::Duration;
use support::{Server, json as reply};

fn busy() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [("retry-after", "0")],
        "busy",
    )
        .into_response()
}

fn stream(data: &'static str) -> Response {
    ([("content-type", "text/event-stream; charset=utf-8")], data).into_response()
}

#[tokio::test]
async fn normalized_base_paths_and_encoded_identifiers() -> Result<()> {
    let server = Server::new(vec![reply(json!({"domains":[]})), reply(json!({}))]).await;
    let client = Client::with_options(
        "td_test",
        Options {
            base_url: format!("{}/api/v2/api/v2/", server.base),
            ..Default::default()
        },
    )?;
    client.mailboxes().list_system_domains().await?;
    client
        .webhooks()
        .update("id?/test#", &json!({"enabled":false}))
        .await?;
    assert!(server.take("GET", "/system-domains").body.is_empty());
    assert_eq!(
        server.take("PUT", "/webhooks/id%3F%2Ftest%23").json()["enabled"],
        false
    );
    assert!(Client::new("Bearer td_test").is_err());
    assert!(
        Client::with_options(
            "td_test",
            Options {
                base_url: "https://user@mx.test".into(),
                ..Default::default()
            }
        )
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn a_retry_limit_preserves_the_final_error_and_request_id() -> Result<()> {
    let last = (
        StatusCode::TOO_MANY_REQUESTS,
        [("x-request-id", "req-1"), ("ratelimit-reset", "1")],
        reply(json!({"error":"rate_limited","message":"try later","details":{"limit":5}})),
    )
        .into_response();
    let server = Server::new(vec![busy(), last]).await;
    let client = Client::with_options(
        "td_test",
        Options {
            base_url: server.base.clone(),
            max_retries: 1,
            ..Default::default()
        },
    )?;
    let Err(Error::Api(error)) = client.mailboxes().me().await else {
        panic!("expected API error")
    };
    assert_eq!(error.request_id.as_deref(), Some("req-1"));
    assert_eq!(error.status, 429);
    assert_eq!(error.code, "rate_limited");
    assert_eq!(error.details["limit"], 5);
    assert_eq!(error.retry_after, Some(Duration::from_secs(1)));
    assert_eq!(server.count(), 2);
    Ok(())
}

#[tokio::test]
async fn long_retry_hints_and_redirects_return_immediately() {
    let server = Server::new(vec![
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [("retry-after", "120")],
            "<html>busy</html>",
        )
            .into_response(),
        (StatusCode::FOUND, [("location", "/other")]).into_response(),
    ])
    .await;
    for status in [503, 302] {
        let Err(Error::Api(error)) = server.client.mailboxes().me().await else {
            panic!("expected API error")
        };
        assert_eq!(error.status, status);
        assert!(!error.message.contains("<html>"));
    }
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn do_not_replay_writes_deleting_reads_or_poll_requests() {
    let server = Server::new((0..5).map(|_| busy()).collect()).await;
    let ca = server.client.catch_all();
    let boxes = server.client.mailboxes();
    assert!(matches!(boxes.delete("a").await, Err(Error::Api(_))));
    assert!(matches!(
        ca.message("private", "m").read_and_delete("0s").await,
        Err(Error::Api(_))
    ));
    let query = InboxQuery {
        delete_after: Some("10s"),
        ..Default::default()
    };
    assert!(matches!(
        ca.list_messages("private", "*", query).await,
        Err(Error::Api(_))
    ));
    assert!(matches!(
        boxes.wait_for_email("a", Duration::from_secs(10)).await,
        Err(Error::Api(_))
    ));
    assert!(matches!(
        ca.stream_messages("private", "*").await,
        Err(Error::Api(_))
    ));
    server.take("DELETE", "/accounts/a");
    server.take("GET", "/domains/private/messages/m?delete=0s");
    server.take("GET", "/domains/private/inboxes/*?delete=10s");
    server.take("GET", "/accounts/a/messages?page=1");
    server.take("GET", "/domains/private/stream");
    assert_eq!(server.count(), 0);
}

#[tokio::test]
async fn stream_preserves_multiple_events_and_stops_on_server_drain() -> Result<()> {
    let server = Server::new(vec![stream(
        ": ping\n\ndata: {\"id\":\"a\"}\n\nevent: message\ndata: {\"id\":\"b\"}\n\nevent: reconnect\ndata: {\"retry_ms\":1000}\n\ndata: {\"id\":\"c\"}\n\n"
    )]).await;
    let mut events = server
        .client
        .catch_all()
        .stream_messages("private", "qa")
        .await?;
    assert_eq!(events.next_message().await?.id, "a");
    assert_eq!(events.next_message().await?.id, "b");
    let Err(Error::Api(error)) = events.next_message().await else {
        panic!("expected reconnect")
    };
    assert_eq!(error.code, "reconnect");
    assert_eq!(error.status, 200);
    assert_eq!(error.details["retry_ms"], 1000);
    assert!(matches!(
        events.next_message().await,
        Err(Error::Disconnected)
    ));
    assert_eq!(
        server.take("GET", "/domains/private/stream/qa").headers["accept"],
        "text/event-stream"
    );
    Ok(())
}

#[tokio::test]
async fn errors_disconnection_and_truncation_are_not_mail() -> Result<()> {
    let server = Server::new(vec![
        stream("event: error\ndata: {\"error\":\"slow_consumer\"}\n\n"),
        stream("event: quota_exceeded\ndata: {}\n\n"),
        stream("data: {\"id\":\"partial\"}\n"),
        stream("data: {}\n\n"),
        reply(json!({})),
    ])
    .await;
    let ca = server.client.catch_all();
    for code in ["slow_consumer", "quota_exceeded"] {
        let mut events = ca.stream_messages("private", "*").await?;
        let Err(Error::Api(error)) = events.next_message().await else {
            panic!("expected SSE error")
        };
        assert_eq!(error.code, code);
    }
    let mut events = ca.stream_messages("private", "*").await?;
    assert!(matches!(
        events.next_message().await,
        Err(Error::Disconnected)
    ));
    let mut events = ca.stream_messages("private", "*").await?;
    assert!(matches!(events.next_message().await, Err(Error::Json(_))));
    assert!(matches!(
        ca.stream_messages("private", "*").await,
        Err(Error::Protocol(_))
    ));
    Ok(())
}
