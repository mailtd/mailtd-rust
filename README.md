<p align="center">
  <a href="https://mail.td">
    <img src="https://mail.td/logo-readme.svg" width="180" alt="Mail.td">
  </a>
</p>

<p align="center">
  <a href="https://crates.io/crates/mailtd"><img src="https://img.shields.io/crates/v/mailtd" alt="Crates.io Version"></a>
  <a href="https://crates.io/crates/mailtd"><img src="https://img.shields.io/crates/d/mailtd" alt="Crates.io Downloads"></a>
  <img src="https://img.shields.io/badge/Rust-Edition_2024-B7410E" alt="Rust edition 2024">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-4C9A2A" alt="MIT License"></a>
</p>

# Mail.td Rust SDK

Receive email in a password-protected mailbox or give each integration test its own private inbox.
Version 3 uses Tokio, reqwest and rustls to access the [Mail.td HTTP API v2](https://mail.td/api/v2/docs).

[Installation](#installation) · [Quick mailbox](#quick-mailbox) · [Private inboxes](#private-inboxes) · [Personal mailboxes](#personal-mailboxes) · [Live messages](#live-messages) · [Errors](#errors-and-retries)

## Installation

Requires Rust 1.85 or later (Rust edition 2024). Add `mailtd` and `tokio` to your project:

```bash
cargo add mailtd
cargo add tokio --features macros,rt
```

Or add them directly to `Cargo.toml`:

```toml
[dependencies]
mailtd = "3"
tokio = { version = "1", features = ["macros", "rt"] }
```

You can [create a guest mailbox](#quick-mailbox) without an API token.
For the authenticated examples, create a [personal API token](https://mail.td/pro/tokens) with `personal_full` access.
The examples use the live API by default. In Bash, enter the token without saving it in shell history.

```bash
read -r -s -p "Mail.td API token: " MAILTD_TOKEN
echo
export MAILTD_TOKEN
```

Save a complete example as `src/main.rs` and run `cargo run`.
Reuse a `Client` across requests. Cloning it shares the HTTP connection pool.

## Quick mailbox

The generated password is six characters long and includes uppercase letters, lowercase letters and digits.

`quick()` generates a random address on the default system domain or the first available
system domain. A guest client solves proof of work automatically.

```no_run
use mailtd::Client;

#[tokio::main(flavor = "current_thread")]
async fn main() -> mailtd::Result<()> {
    let mailbox = Client::guest()?.quick().await?;
    let reader = Client::new(&mailbox.token)?;
    let page = reader.mailboxes().list_messages(&mailbox.id, 1).await?;
    println!("{} has {} messages on page one", mailbox.address, page.messages.len());
    Ok(())
}
```

To create a mailbox with your API token, call `quick()` on the authenticated client.

```no_run
use mailtd::Client;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(&std::env::var("MAILTD_TOKEN")?)?;
    let mailbox = client.quick().await?;
    println!("{}", mailbox.address);
    Ok(())
}
```

A token client always uses its own credentials and never switches to guest mode.
Both calls return a `QuickMailbox` with `id`, `address`, `token` and `password`.
Keep the token and generated password out of logs. Save the password securely if you
plan to reopen the mailbox. The original client keeps its credentials.

## Private inboxes

Mail.td is receive-only. HTTP injection delivers a test message directly to your private inbox.
The example uses a unique address, checks for a routing rule that dropped the message
and verifies the stored subject by message ID. A workspace token with write access also works here.

```no_run
use mailtd::{Client, Email, Injection};
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(&std::env::var("MAILTD_TOKEN")?)?;
    let testing = client.catch_all();
    let hosted = testing.active_hosted_domain().await?.ok_or("No active hosted domain")?;
    let run = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let inbox = format!("invoice-{run}");
    let email = Email::text("billing@example.com", "Monthly invoice #1042", "Your invoice is ready.");

    let receipt = testing.inject_email(&hosted.domain, &inbox, &email).await?;
    let Injection::Stored { id } = receipt else {
        return Err("A routing rule dropped the message".into());
    };

    let message = testing.message(&hosted.domain, &id).get().await?;
    let subject = message.subject.ok_or("Missing subject")?;
    assert_eq!(subject, email.subject);
    println!("{subject}");
    Ok(())
}
```

On success, the program prints `Monthly invoice #1042`.

To exercise SMTP delivery, have your application send mail to `{inbox}@{domain}` instead.
Call `testing.wait_for_email(&hosted.domain, &inbox, 30).await?` for one server-side wait.
Existing mail can return immediately. An empty result is `None`.

## Personal mailboxes

Choose a new password for this mailbox. Keep it separate from your API token.

```bash
read -r -s -p "New mailbox password: " MAILTD_MAILBOX_PASSWORD
echo
export MAILTD_MAILBOX_PASSWORD
```

Each run creates a mailbox that remains available after the program exits.
Send an email with the subject `Hello Mail.td` to the printed address within 60 seconds.
The program prints the subject of the first message it receives.

```no_run
use mailtd::Client;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(&std::env::var("MAILTD_TOKEN")?)?;
    let boxes = client.mailboxes();
    let domains = boxes.list_available_domains().await?;
    let domain = domains.first().ok_or("No available mailbox domain")?;
    let run = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let address = format!("qa-{run:x}@{}", domain.domain);
    let password = std::env::var("MAILTD_MAILBOX_PASSWORD")?;
    let account = boxes.create(&address, &password).await?;
    println!("Send a test message to {}", account.address);

    match boxes.wait_for_email(&account.id, Duration::from_secs(60)).await? {
        Some(first) => {
            let mail = boxes.get_message(&account.id, &first.id).await?;
            println!("{}", mail.subject.as_deref().unwrap_or("(no subject)"));
        }
        None => println!("No message arrived. Check mailbox {} later.", account.id),
    }
    Ok(())
}
```

`list_available_domains` includes eligible system domains and your verified custom domains.
Personal mailbox waits poll page one every two seconds.

To reopen a mailbox, call `boxes.exchange_token(&address, &password).await?` with its address and password.
For a mailbox in your personal history, use `boxes.switch_history_mailbox(&account.id).await?`.
Both return a mailbox token and leave the current client unchanged. Use a separate client
for the mailbox token and keep it out of logs.

## Live messages

Subscribe to the `qa` inbox across active private domains, or replace `"private"` with one domain.
Use `"*"` as the inbox to listen across all inboxes.

```no_run
use mailtd::Client;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(&std::env::var("MAILTD_TOKEN")?)?;
    let mut events = client.catch_all().stream_messages("private", "qa").await?;
    let event = events.next_message().await?;
    println!("Received {}", event.id);
    Ok(())
}
```

Call `next_message` again for more events. Dropping the subscription closes it.
A disconnect or terminal event ends the subscription. On server drain, `Error::Api` carries the
code `reconnect` and a `retry_ms` hint in `details`. Reconnect explicitly, check the inbox
for missed messages and deduplicate by ID.

## API guide

| Entry point | Operations |
| --- | --- |
| `client.quick().await` | Create a random mailbox and get its credentials |
| `client.mailboxes()` | Personal accounts, messages, attachments, history and custom domains |
| `client.catch_all()` | Private domains, inboxes, injection, long polling, SSE and SMTP load tests |
| `client.catch_all().message(domain, id)` | Read headers, links, text, HTML, SMTP logs, attachments or the original email |
| `client.catch_all().rules(domain)` | Manage routing rules and inspect deliveries |
| `client.webhooks()` | Manage outgoing webhooks, inbound endpoints and signing secrets |
| `client.workspace()` | Manage members and read plans and usage |
| `client.tokens()` | Create personal or scoped tokens, inspect access and revoke credentials |

- Pass an `InboxQuery` to `list_messages`. Put the response's `next_cursor.as_deref()` into the next
  query's `cursor` until the cursor is absent or empty. Use `cursor` or `skip` individually.
  Setting `delete_after` schedules deletion of the returned messages.
- `Message` exposes common fields directly. Additional fields use their original API names in
  `message.fields`. Raw messages and attachments are returned as bytes. Management operations
  use `serde_json::Value` to preserve endpoint-specific keys, including explicit nulls.
- Load tests count messages and discard their contents. Use `recipient_prefix` or `header_token`
  only for test traffic. Pass the original `session_id` to `stop_load_test`.

## Errors and retries

`Error::Api` contains the HTTP status, error code, request ID, details and optional retry delay.
A terminal SSE event may have HTTP status 200 because the connection was already open.
Transport, JSON and protocol errors are separate variants.

Read-only GET requests retry up to three times on HTTP 429 or 503. The client respects
`Retry-After` and `RateLimit-Reset`. Delays above 30 seconds return the error immediately.
Without a hint the delay starts at 500 ms and doubles. Writes, reads with deletion, personal mailbox
polling and SSE subscriptions are never automatically replayed.

`quick()` returns HTTP and network errors immediately, including during domain lookup.
Only a valid guest proof challenge triggers another creation attempt. The client waits
at least one second per challenge and accepts up to three difficulty increases.

Use `Client::with_options` or `Client::guest_with_options` to configure a custom API root,
timeouts or `max_retries: 0`. Use the same options for the mailbox reader.
The default request deadline and SSE idle timeout are 30 seconds. Private long polls
allow at least the requested wait plus 10 seconds per attempt.

### Troubleshooting

| Symptom | What to check |
| --- | --- |
| HTTP 400 on mailbox creation | Use 1–20 characters before `@`. Use lowercase ASCII letters, digits, dots, underscores or hyphens. Start and end with a letter or digit. |
| HTTP 401 or 403 | Check which token the client uses. A scoped workspace token only covers its workspace. |
| HTTP 429 on creation | Space creation attempts at least one second apart, including failed attempts. Respect the server's retry delay. |
| No message arrived | Check the recipient address and read the same mailbox again. Running the entire example creates a different address. |

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo doc --no-deps
```

Tests use a loopback HTTP server. They require no Mail.td credentials.
The README is also the crate documentation. Cargo compiles its examples during doctests.

## License

Released under the MIT License. See `LICENSE` in the crate root.
