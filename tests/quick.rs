mod support;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mailtd::{Client, Error, Options, Result};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use support::{Request, Server, json as reply};

fn options(server: &Server) -> Options {
    Options {
        base_url: server.base.clone(),
        ..Default::default()
    }
}

fn domains() -> Response {
    reply(json!({"domains":[{"domain":"mx.test"},{"domain":"other.test"}]}))
}

fn created(request: &Request) -> Response {
    (
        StatusCode::CREATED,
        reply(json!({
            "id":"a", "address":request.json()["address"], "token":"mailbox"
        })),
    )
        .into_response()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn verify(body: &Value, difficulty: u32, start: u64) {
    let proof = &body["pow"];
    let timestamp = proof["t"].as_u64().unwrap();
    let nonce = proof["n"].as_str().unwrap();
    assert!((start..=now()).contains(&timestamp));
    assert!(!nonce.is_empty() && nonce.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(proof["d"], difficulty);
    let address = body["address"].as_str().unwrap().trim().to_lowercase();
    let hash = digest(&SHA256, format!("{address}{timestamp}{nonce}").as_bytes());
    let bits = hash
        .as_ref()
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |i| byte >> i & 1));
    assert!(bits.take(difficulty as usize).all(|bit| bit == 0));
}

#[tokio::test]
async fn guest_solves_challenge_and_reads_with_a_separate_client() -> Result<()> {
    let mut challenged = None;
    let mut call = 0;
    let server = Server::respond(move |request| {
        call += 1;
        match call {
            1 => reply(json!({"domains":[
                {"domain":"paid.test","default":true,"pro_only":true},
                {"domain":"first.test"}, {"domain":"MX.test","default":true}
            ]})),
            2 => {
                challenged = Some(Instant::now());
                reply(json!({"status":"retry","required_difficulty":16,"token":"once","expires_at":now()+300}))
            }
            3 => {
                assert!(challenged.unwrap().elapsed() >= Duration::from_secs(1));
                created(request)
            }
            4 => reply(json!({"page":1,"messages":[]})),
            _ => domains(),
        }
    }).await;
    let guest = Client::guest_with_options(options(&server))?;
    let start = now();
    let mailbox = guest.quick().await?;
    assert_eq!(mailbox.id, "a");
    let local = mailbox.address.strip_suffix("@mx.test").unwrap();
    assert_eq!(local.len(), 16);
    assert!(
        local
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    );
    let password = mailbox.password.as_bytes();
    assert_eq!(password.len(), 6);
    assert!(password.iter().all(u8::is_ascii_alphanumeric));
    assert!(password.iter().any(u8::is_ascii_uppercase));
    assert!(password.iter().any(u8::is_ascii_lowercase));
    assert!(password.iter().any(u8::is_ascii_digit));

    server.take_with_auth("GET", "/system-domains", None);
    let first = server.take_with_auth("POST", "/accounts", None).json();
    let second = server.take_with_auth("POST", "/accounts", None).json();
    verify(&first, 15, start);
    verify(&second, 16, first["pow"]["t"].as_u64().unwrap() + 1);
    assert!(first["pow"].get("token").is_none());
    assert_eq!(second["pow"]["token"], "once");
    for body in [first, second] {
        assert_eq!(body.as_object().unwrap().len(), 3);
        assert_eq!(body["address"], mailbox.address);
        assert!(body["password"] == mailbox.password);
    }

    let reader = Client::with_options(&mailbox.token, options(&server))?;
    reader.mailboxes().list_messages(&mailbox.id, 1).await?;
    server.take_with_auth("GET", "/accounts/a/messages?page=1", Some("Bearer mailbox"));
    guest.mailboxes().list_system_domains().await?;
    server.take_with_auth("GET", "/system-domains", None);
    Ok(())
}

#[tokio::test]
async fn token_clients_create_without_proof_or_profile_lookup() -> Result<()> {
    let server = Server::respond(|request| {
        if request.body.is_empty() {
            domains()
        } else {
            created(request)
        }
    })
    .await;
    for token in ["td_test", "opaque"] {
        let client = Client::with_options(token, options(&server))?;
        let mailbox = client.quick().await?;
        assert!(mailbox.address.ends_with("@mx.test"));
        let auth = format!("Bearer {token}");
        server.take_with_auth("GET", "/system-domains", Some(&auth));
        let body = server
            .take_with_auth("POST", "/accounts", Some(&auth))
            .json();
        assert!(body == json!({"address":mailbox.address,"password":mailbox.password}));
    }
    Ok(())
}

#[tokio::test]
async fn invalid_credentials_and_challenges_never_trigger_guest_fallback() -> Result<()> {
    for token in ["", " ", "Bearer token", "bad\nvalue"] {
        assert!(matches!(Client::new(token), Err(Error::Invalid(_))));
    }
    let challenge = json!({"status":"retry","required_difficulty":16,"token":"once"});
    let server = Server::new(vec![domains(), reply(challenge.clone())]).await;
    assert!(matches!(
        server.client.quick().await,
        Err(Error::Protocol(_))
    ));
    server.take("GET", "/system-domains");
    assert!(server.take("POST", "/accounts").json().get("pow").is_none());
    assert_eq!(server.count(), 0);

    for (key, invalid) in [
        ("required_difficulty", json!(15)),
        ("required_difficulty", json!(24)),
        ("required_difficulty", json!(16.5)),
        ("token", json!(" ")),
        ("token", Value::Null),
        ("id", json!("a")),
        ("address", json!("a@mx.test")),
    ] {
        let mut body = challenge.clone();
        body[key] = invalid;
        let server = Server::new(vec![domains(), reply(body)]).await;
        let guest = Client::guest_with_options(options(&server))?;
        assert!(matches!(guest.quick().await, Err(Error::Protocol(_))));
        assert_eq!(server.count(), 2);
    }
    Ok(())
}

#[tokio::test]
async fn stops_after_three_step_ups() -> Result<()> {
    let mut replies = vec![domains()];
    for difficulty in 16..=19 {
        replies.push(reply(
            json!({"status":"retry","required_difficulty":difficulty,
            "token":format!("once-{difficulty}")}),
        ));
    }
    let server = Server::new(replies).await;
    let guest = Client::guest_with_options(options(&server))?;
    assert!(matches!(
        guest.quick().await,
        Err(Error::Protocol("mailbox proof challenge limit reached"))
    ));
    server.take_with_auth("GET", "/system-domains", None);
    for difficulty in 15..=18 {
        let body = server.take_with_auth("POST", "/accounts", None).json();
        if difficulty > 15 {
            assert_eq!(body["pow"]["token"], format!("once-{difficulty}"));
        }
    }
    assert_eq!(server.count(), 0);
    Ok(())
}

#[tokio::test]
async fn failures_are_not_replayed_or_returned_as_mailboxes() -> Result<()> {
    for on_post in [false, true] {
        let mut replies = vec![];
        if on_post {
            replies.push(domains());
        }
        replies.push((StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")]).into_response());
        let server = Server::new(replies).await;
        assert!(matches!(server.client.quick().await, Err(Error::Api(e)) if e.status == 429));
        assert_eq!(server.count(), if on_post { 2 } else { 1 });
    }
    let server = Server::respond(|request| {
        if request.body.is_empty() {
            return domains();
        }
        reply(json!({"id":"a","address":request.json()["address"],"token":""}))
    })
    .await;
    assert!(matches!(
        server.client.quick().await,
        Err(Error::Protocol(_))
    ));
    assert_eq!(server.count(), 2);
    Ok(())
}
