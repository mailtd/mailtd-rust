mod support;

use axum::{http::StatusCode, response::IntoResponse};
use mailtd::{Client, Email, Error, InboxQuery, Injection, Options, Result, Role, Scope, Sort};
use serde_json::json;
use std::time::Duration;
use support::{Server, json as reply};

#[tokio::test]
async fn personal_domain_list_respects_ownership_and_status() -> Result<()> {
    let server = Server::new(vec![
        reply(json!({"domains":[{"domain":"mx.test","default":true}]})),
        reply(json!({"status":"active","downgraded":false})),
        reply(json!({"domains":[
            {"domain":"MX.test","verify_status":"verified"},
            {"domain":"new.test","verify_status":"pending"},
            {"domain":"mine.test","verify_status":"verified","verify_token":"secret"}
        ]})),
    ])
    .await;
    let domains = server.client.mailboxes().list_available_domains().await?;
    assert_eq!(domains.len(), 2);
    assert!(domains[0].default);
    assert!(domains[1].custom);
    assert_eq!(domains[1].domain, "mine.test");
    assert!(!format!("{domains:?}").contains("secret"));
    server.take("GET", "/system-domains");
    server.take("GET", "/user/me");
    server.take("GET", "/user/domains");
    Ok(())
}

#[tokio::test]
async fn mailbox_and_downgraded_credentials_do_not_request_personal_domains() -> Result<()> {
    let server = Server::new(vec![
        reply(json!({"domains":[]})),
        reply(json!({"domains":[]})),
        reply(json!({"status":"active","downgraded":true})),
    ])
    .await;
    let client = Client::with_options(
        "mailbox",
        Options {
            base_url: server.base.clone(),
            ..Default::default()
        },
    )?;
    assert!(
        client
            .mailboxes()
            .list_available_domains()
            .await?
            .is_empty()
    );
    assert_eq!(server.count(), 1);
    assert!(
        server
            .client
            .mailboxes()
            .list_available_domains()
            .await?
            .is_empty()
    );
    assert_eq!(server.count(), 3);
    Ok(())
}

#[tokio::test]
async fn creating_and_reopening_mail_does_not_replace_the_callers_identity() -> Result<()> {
    let session = json!({"id":"a","address":"qa@mx.test","token":"mailbox"});
    let server = Server::new(vec![
        reply(session.clone()),
        reply(session.clone()),
        reply(session),
        reply(json!({"page":1,"messages":[{"id":"m","subject":null}]})),
        reply(json!({"id":"m","text_body":"hello"})),
        b"\x00\xff\r\n".to_vec().into_response(),
    ])
    .await;
    let boxes = server.client.mailboxes();
    let account = boxes.create("qa@mx.test", "test-password").await?;
    assert_eq!(
        boxes
            .exchange_token(&account.address, "test-password")
            .await?
            .token,
        "mailbox"
    );
    assert_eq!(
        boxes.switch_history_mailbox(&account.id).await?.id,
        account.id
    );
    let first = boxes
        .wait_for_email(&account.id, Duration::from_secs(5))
        .await?
        .unwrap();
    assert_eq!(
        boxes.get_message(&account.id, &first.id).await?.fields["text_body"],
        "hello"
    );
    assert_eq!(
        boxes.download_attachment("a", "m", 0).await?.as_ref(),
        b"\x00\xff\r\n"
    );
    let payload = server.take("POST", "/accounts").json();
    assert_eq!(
        payload,
        json!({"address":"qa@mx.test","password":"test-password"})
    );
    assert_eq!(server.take("POST", "/token").json(), payload);
    server.take("POST", "/history/mailboxes/a/switch");
    server.take("GET", "/accounts/a/messages?page=1");
    server.take("GET", "/accounts/a/messages/m");
    server.take("GET", "/accounts/a/messages/m/attachments/0");
    Ok(())
}

#[tokio::test]
async fn private_injection_distinguishes_delivered_dropped_and_malformed() -> Result<()> {
    let server = Server::new(vec![
        reply(json!({"id":"m"})),
        reply(json!({"id":"m","subject":"Invoice"})),
        reply(json!({"status":"dropped","dropped":true})),
        reply(json!({"status":"ok"})),
    ])
    .await;
    let ca = server.client.catch_all();
    let email = Email::text("qa@example.com", "Invoice", "Your invoice is ready.");
    let result = ca.inject_email("mx.test", "qa+1", &email).await?;
    let Injection::Stored { id } = result else {
        panic!("expected a stored message")
    };
    assert_eq!(
        ca.message("mx.test", &id).get().await?.subject.as_deref(),
        Some("Invoice")
    );
    let raw = b"Subject: raw\r\n\r\n\xff\0";
    assert_eq!(
        ca.inject_raw_email("mx.test", "qa", &raw[..]).await?,
        Injection::Dropped
    );
    assert!(matches!(
        ca.inject_email("mx.test", "qa", &email).await,
        Err(Error::Protocol(_))
    ));
    let request = server.take("POST", "/domains/mx.test/inboxes/qa+1");
    assert_eq!(request.json()["subject"], "Invoice");
    server.take("GET", "/domains/mx.test/messages/m");
    let raw_request = server.take("POST", "/domains/mx.test/inboxes/qa");
    assert_eq!(raw_request.headers["content-type"], "message/rfc822");
    assert_eq!(raw_request.body.as_ref(), raw);
    Ok(())
}

#[tokio::test]
async fn pagination_and_server_wait_keep_their_wire_format() -> Result<()> {
    let server = Server::new(vec![
        reply(json!({"domain":"private","to":"qa","msgs":[]})),
        reply(json!({"domain":"private","to":"*","msgs":[{"id":"m"}],"next_cursor":"next"})),
    ])
    .await;
    let ca = server.client.catch_all();
    assert!(ca.wait_for_email("private", "qa", 60).await?.is_none());
    let query = InboxQuery {
        cursor: Some("a+b/="),
        sort: Some(Sort::Descending),
        full: Some(false),
        ..Default::default()
    };
    let page = ca.list_messages("private", "*", query).await?;
    assert_eq!(page.next_cursor.as_deref(), Some("next"));
    assert_eq!(page.msgs[0].id, "m");
    server.take("GET", "/domains/private/inboxes/qa?limit=1&wait=60s");
    server.take(
        "GET",
        "/domains/private/inboxes/*?cursor=a%2Bb%2F%3D&sort=descending&full=false",
    );
    Ok(())
}

#[tokio::test]
async fn invalid_or_ambiguous_inputs_never_reach_the_server() {
    let server = Server::new(vec![]).await;
    let ca = server.client.catch_all();
    let query = InboxQuery {
        cursor: Some("next"),
        skip: Some(0),
        ..Default::default()
    };
    assert!(matches!(
        ca.list_messages("private", "*", query).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        ca.wait_for_email("private", "qa", 61).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        ca.inject_raw_email("private", "qa", "test").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        ca.delete_inbox("mx.test", "*").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        ca.stop_load_test("mx.test", " ").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        server.client.mailboxes().delete("..").await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(server.count(), 0);
}

#[tokio::test]
async fn rules_webhooks_roles_and_scopes_use_separate_contracts() -> Result<()> {
    let server = Server::new((0..7).map(|_| reply(json!({}))).collect()).await;
    let client = &server.client;
    let hooks = client.webhooks();
    hooks.update("w", &json!({"enabled":false})).await?;
    hooks.update("w", &json!({"domain_id":null})).await?;
    hooks.rotate_inbound_secret("h", None).await?;
    hooks.rotate_inbound_secret("h", Some("example")).await?;
    client.tokens().create_scoped("ci", Scope::Read).await?;
    client
        .workspace()
        .update_member_role("a", Role::Viewer)
        .await?;
    client.catch_all().rules("mx.test").disable("r").await?;
    assert_eq!(
        server.take("PUT", "/webhooks/w").json(),
        json!({"enabled":false})
    );
    assert_eq!(
        server.take("PUT", "/webhooks/w").json(),
        json!({"domain_id":null})
    );
    assert!(
        server
            .take("POST", "/inbound-endpoints/h/rotate")
            .body
            .is_empty()
    );
    assert_eq!(
        server.take("POST", "/inbound-endpoints/h/rotate").json()["signing_secret"],
        "example"
    );
    assert_eq!(
        server.take("POST", "/tokens").json(),
        json!({"access_mode":"catchall_scoped","name":"ci","scope":"read"})
    );
    assert_eq!(
        server.take("PATCH", "/team/members/a").json(),
        json!({"role":"viewer"})
    );
    server.take("POST", "/domains/mx.test/rules/r/disable");
    Ok(())
}

#[tokio::test]
async fn load_test_stop_identifies_the_session() -> Result<()> {
    let server = Server::new(vec![
        reply(json!({"session_id":"first"})),
        reply(json!({"active":true})),
        reply(json!({"stopped":true})),
    ])
    .await;
    let ca = server.client.catch_all();
    let session = ca.start_load_test("mx.test", 0).await?;
    assert_eq!(ca.load_test_status("mx.test").await?["active"], true);
    ca.stop_load_test("mx.test", session["session_id"].as_str().unwrap())
        .await?;
    assert_eq!(
        server
            .take("POST", "/domains/mx.test/load-test/start")
            .json()["duration_minutes"],
        0
    );
    server.take("GET", "/domains/mx.test/load-test/status");
    server.take("POST", "/domains/mx.test/load-test/stop?session_id=first");
    Ok(())
}

#[tokio::test]
async fn source_download_distinguishes_no_content_from_empty_file() -> Result<()> {
    let server = Server::new(vec![
        StatusCode::NO_CONTENT.into_response(),
        Vec::<u8>::new().into_response(),
    ])
    .await;
    let message = server
        .client
        .catch_all()
        .inbox_message("mx.test", "qa", "m");
    assert!(matches!(message.raw().await, Err(Error::Protocol(_))));
    assert!(message.download_attachment("a/b").await?.is_empty());
    server.take("GET", "/domains/mx.test/inboxes/qa/messages/m/raw");
    server.take(
        "GET",
        "/domains/mx.test/inboxes/qa/messages/m/attachments/a%2Fb",
    );
    Ok(())
}
