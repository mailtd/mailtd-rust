use std::{
    fmt::Write,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use reqwest::StatusCode;
use ring::{digest, rand};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, oneshot};

use crate::{
    Client, Error, Result,
    client::{Credential, valid_token},
};

const INITIAL_DIFFICULTY: u32 = 15;
const MAX_DIFFICULTY: u32 = 23;
const MAX_STEP_UPS: usize = 3;

// Bound CPU use even when many clients share the blocking pool.
static WORKERS: Semaphore = Semaphore::const_new(2);

/// A random mailbox and its credentials. Keep the password and token private.
pub struct QuickMailbox {
    pub id: String,
    pub address: String,
    pub token: String,
    pub password: String,
}

impl Client {
    /// Create a random mailbox on a system domain. Only guests solve proof of work.
    /// The returned mailbox token leaves this client's credentials unchanged.
    pub async fn quick(&self) -> Result<QuickMailbox> {
        let guest = self.credential == Credential::Guest;
        let boxes = self.mailboxes();
        let domains = boxes.system_domains(false).await?;
        let domain = domains
            .iter()
            .filter(|item| !guest || !item.pro_only)
            .min_by_key(|item| !item.default)
            .ok_or(Error::Protocol("no available system domain"))?;
        let domain = domain.domain.trim().to_ascii_lowercase();
        if domain.is_empty() || domain.contains('@') || domain.contains(char::is_whitespace) {
            return Err(Error::Protocol("invalid system domain"));
        }

        let rng = rand::SystemRandom::new();
        let local = u64::from_be_bytes(random_bytes(&rng)?);
        let address = format!("{local:016x}@{domain}");
        let password = quick_password(&rng)?;
        let mut difficulty = INITIAL_DIFFICULTY;
        let mut challenges = Vec::<String>::new();
        loop {
            let proof = if guest {
                let mut proof = solve(&address, difficulty).await?;
                if let Some(token) = challenges.last() {
                    proof["token"] = Value::String(token.clone());
                }
                Some(proof)
            } else {
                None
            };
            let (status, body) = boxes
                .credentials::<Value>("accounts", &address, &password, proof)
                .await?;
            let token = body["token"].as_str().unwrap_or_default();
            if challenges.iter().any(|prior| prior == token) {
                return Err(Error::Protocol("reused mailbox challenge token"));
            }
            if body["status"] != "retry" {
                let id = body["id"].as_str().unwrap_or_default();
                if id.trim().is_empty() || body["address"] != address || !valid_token(token) {
                    return Err(Error::Protocol("invalid mailbox creation response"));
                }
                return Ok(QuickMailbox {
                    id: id.to_owned(),
                    address,
                    token: token.to_owned(),
                    password,
                });
            }

            // A challenge confirms the previous POST did not create an account.
            let required = body["required_difficulty"].as_u64().unwrap_or_default();
            if !guest
                || status != StatusCode::OK
                || body.get("id").is_some()
                || body.get("address").is_some()
                || !valid_token(token)
                || token.len() > 512
                || required <= u64::from(difficulty)
                || required > u64::from(MAX_DIFFICULTY)
            {
                return Err(Error::Protocol("invalid mailbox proof challenge"));
            }
            if challenges.len() == MAX_STEP_UPS {
                return Err(Error::Protocol("mailbox proof challenge limit reached"));
            }
            difficulty = required as u32;
            challenges.push(token.to_owned());
            // The challenge counts against the server's one-creation-per-second limit.
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

fn quick_password(rng: &rand::SystemRandom) -> Result<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    // Reject the partial range at the end of a byte to avoid modulo bias.
    const LIMIT: usize = 256 / ALPHABET.len() * ALPHABET.len();
    loop {
        let bytes = random_bytes::<6>(rng)?;
        if bytes.iter().any(|&b| usize::from(b) >= LIMIT) {
            continue;
        }
        let chars = bytes.map(|b| ALPHABET[usize::from(b) % ALPHABET.len()]);
        if chars.iter().any(u8::is_ascii_uppercase)
            && chars.iter().any(u8::is_ascii_lowercase)
            && chars.iter().any(u8::is_ascii_digit)
        {
            return Ok(chars.into_iter().map(char::from).collect());
        }
    }
}

fn random_bytes<const N: usize>(rng: &rand::SystemRandom) -> Result<[u8; N]> {
    rand::generate(rng)
        .map(|bytes| bytes.expose())
        .map_err(|_| Error::Generation("secure randomness unavailable"))
}

async fn solve(address: &str, difficulty: u32) -> Result<Value> {
    let permit = WORKERS.acquire().await.expect("semaphore is never closed");
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Generation("system clock precedes the Unix epoch"))?
        .as_secs();
    let mut input = format!("{address}{timestamp}");
    let prefix = input.len();
    input.reserve(20);
    let (sender, receiver) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        for nonce in 0..=u64::MAX {
            // Dropping quick() closes the receiver, including during a long search.
            if nonce % 1024 == 0 && sender.is_closed() {
                return;
            }
            input.truncate(prefix);
            write!(input, "{nonce}").unwrap();
            let hash = digest::digest(&digest::SHA256, input.as_bytes());
            let head = u32::from_be_bytes(hash.as_ref()[..4].try_into().unwrap());
            if head.leading_zeros() >= difficulty {
                let _ = sender.send(input.split_off(prefix));
                return;
            }
        }
    });
    let nonce = receiver
        .await
        .map_err(|_| Error::Generation("proof worker stopped"))?;
    Ok(json!({"t": timestamp, "n": nonce, "d": difficulty}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_a_search_releases_the_worker() {
        // An impossible target for the 32-bit prefix keeps the worker busy until cancellation.
        let search = solve("test@mx.test", 33);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), search)
                .await
                .is_err()
        );
        let _permits = tokio::time::timeout(Duration::from_secs(1), WORKERS.acquire_many(2))
            .await
            .expect("cancelled worker still running")
            .unwrap();
    }
}
