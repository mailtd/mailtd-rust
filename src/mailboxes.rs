use std::{collections::HashSet, time::Duration};

use bytes::Bytes;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use crate::{Client, Error, Message, Result, client::Credential};

/// Personal mailboxes protected by a password.
#[derive(Clone, Copy)]
pub struct Mailboxes<'a>(pub(crate) &'a Client);

/// A creation candidate. Custom domain verification secrets are deliberately excluded.
#[derive(Debug, Deserialize)]
pub struct MailboxDomain {
    pub domain: String,
    pub id: Option<String>,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub pro_only: bool,
    pub sort_order: Option<i32>,
    #[serde(skip)]
    pub custom: bool,
    verify_status: Option<String>,
}

/// A newly created or reopened mailbox. Keep its token private.
#[derive(Deserialize)]
pub struct MailboxSession {
    pub id: String,
    pub address: String,
    pub token: String,
    pub suggested_next_difficulty: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct Account {
    pub id: String,
    pub address: String,
    pub quota: i64,
    pub used: i64,
    pub role: String,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
pub struct MailboxPage {
    pub page: u32,
    pub messages: Vec<Message>,
}

#[derive(Deserialize)]
struct Domains {
    domains: Vec<MailboxDomain>,
}

impl Mailboxes<'_> {
    pub async fn list_system_domains(&self) -> Result<Vec<MailboxDomain>> {
        self.system_domains(true).await
    }

    pub(crate) async fn system_domains(&self, retry: bool) -> Result<Vec<MailboxDomain>> {
        let request = self.0.request(Method::GET, &["system-domains"])?;
        let result: Domains = self.0.send_json(request, self.0.timeout, retry).await?;
        if result.domains.iter().any(|item| item.domain.is_empty()) {
            return Err(Error::Protocol("missing system domain"));
        }
        Ok(result.domains)
    }

    /// Include verified custom domains only for an active personal account.
    pub async fn list_available_domains(&self) -> Result<Vec<MailboxDomain>> {
        let mut domains = self.list_system_domains().await?;
        if self.0.credential != Credential::Personal {
            return Ok(domains);
        }
        let user = self.me().await?;
        if user["status"] != "active" || user["downgraded"] != false {
            return Ok(domains);
        }

        let own: Domains = self.0.get(&["user", "domains"]).await?;
        let mut seen: HashSet<_> = domains
            .iter()
            .map(|d| d.domain.to_ascii_lowercase())
            .collect();
        for mut item in own.domains {
            if item.verify_status.as_deref() != Some("verified") {
                continue;
            }
            if item.domain.is_empty() {
                return Err(Error::Protocol("missing custom domain"));
            }
            if seen.insert(item.domain.to_ascii_lowercase()) {
                item.custom = true;
                domains.push(item);
            }
        }
        Ok(domains)
    }

    pub async fn create(&self, address: &str, password: &str) -> Result<MailboxSession> {
        let (_, session) = self
            .credentials("accounts", address, password, None)
            .await?;
        Ok(session)
    }

    /// Issue a mailbox token without changing the caller's current credential.
    pub async fn exchange_token(&self, address: &str, password: &str) -> Result<MailboxSession> {
        let (_, session) = self.credentials("token", address, password, None).await?;
        Ok(session)
    }

    pub(crate) async fn credentials<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        address: &str,
        password: &str,
        pow: Option<Value>,
    ) -> Result<(StatusCode, T)> {
        if address.trim().is_empty() || password.is_empty() {
            return Err(Error::Invalid("missing address or password"));
        }
        let mut body = json!({ "address": address, "password": password });
        if let Some(proof) = pow {
            body["pow"] = proof;
        }
        let request = self.0.request(Method::POST, &[endpoint])?.json(&body);
        self.0
            .send_json_with_status(request, self.0.timeout, false)
            .await
    }

    pub async fn switch_history_mailbox(&self, id: &str) -> Result<MailboxSession> {
        let request = self
            .0
            .request(Method::POST, &["history", "mailboxes", id, "switch"])?;
        self.0.send_json(request, self.0.timeout, false).await
    }

    pub async fn get(&self, account: &str) -> Result<Account> {
        self.0.get(&["accounts", account]).await
    }

    pub async fn delete(&self, account: &str) -> Result<Value> {
        self.0
            .change(Method::DELETE, &["accounts", account], None)
            .await
    }

    pub async fn reset_password(&self, account: &str, password: &str) -> Result<Value> {
        if password.is_empty() {
            return Err(Error::Invalid("missing password"));
        }
        self.0
            .change(
                Method::PUT,
                &["accounts", account, "reset-password"],
                Some(&json!({ "password": password })),
            )
            .await
    }

    pub async fn list_messages(&self, account: &str, page: u32) -> Result<MailboxPage> {
        if page == 0 {
            return Err(Error::Invalid("pages start at 1"));
        }
        self.page(account, page, self.0.timeout, true).await
    }

    async fn page(
        &self,
        account: &str,
        page: u32,
        timeout: Duration,
        retry: bool,
    ) -> Result<MailboxPage> {
        let request = self
            .0
            .request(Method::GET, &["accounts", account, "messages"])?
            .query(&[("page", page)]);
        self.0.send_json(request, timeout, retry).await
    }

    /// Poll the newest page every two seconds. A transport failure is never an empty inbox.
    pub async fn wait_for_email(
        &self,
        account: &str,
        timeout: Duration,
    ) -> Result<Option<Message>> {
        if timeout.is_zero() {
            return Err(Error::Invalid("expected a positive timeout"));
        }
        let start = Instant::now();
        while let Some(remaining) = timeout
            .checked_sub(start.elapsed())
            .filter(|d| !d.is_zero())
        {
            let page = self
                .page(account, 1, remaining.min(self.0.timeout), false)
                .await?;
            if let Some(first) = page.messages.into_iter().next() {
                return Ok(Some(first));
            }
            sleep(
                timeout
                    .saturating_sub(start.elapsed())
                    .min(Duration::from_secs(2)),
            )
            .await;
        }
        Ok(None)
    }

    pub async fn get_message(&self, account: &str, id: &str) -> Result<Message> {
        self.0.get(&["accounts", account, "messages", id]).await
    }

    pub async fn get_source(&self, account: &str, id: &str) -> Result<Bytes> {
        self.0
            .download(
                &["accounts", account, "messages", id, "source"],
                "message/rfc822",
            )
            .await
    }

    pub async fn download_attachment(&self, account: &str, id: &str, index: u32) -> Result<Bytes> {
        self.0
            .download(
                &[
                    "accounts",
                    account,
                    "messages",
                    id,
                    "attachments",
                    &index.to_string(),
                ],
                "*/*",
            )
            .await
    }

    pub async fn mark_read(&self, account: &str, id: &str) -> Result<Value> {
        self.0
            .change(
                Method::PUT,
                &["accounts", account, "messages", id, "read"],
                None,
            )
            .await
    }

    pub async fn mark_many_read(&self, account: &str, ids: &[&str]) -> Result<Value> {
        if !(1..=200).contains(&ids.len()) {
            return Err(Error::Invalid("provide 1 to 200 IDs"));
        }
        self.0
            .change(
                Method::PUT,
                &["accounts", account, "messages", "read"],
                Some(&json!({ "ids": ids })),
            )
            .await
    }

    pub async fn mark_all_read(&self, account: &str) -> Result<Value> {
        self.0
            .change(
                Method::PUT,
                &["accounts", account, "messages", "read"],
                Some(&json!({ "all": true })),
            )
            .await
    }

    pub async fn delete_message(&self, account: &str, id: &str) -> Result<Value> {
        self.0
            .change(Method::DELETE, &["accounts", account, "messages", id], None)
            .await
    }

    pub async fn clear_messages(&self, account: &str) -> Result<Value> {
        self.0
            .change(Method::DELETE, &["accounts", account, "messages"], None)
            .await
    }

    pub async fn me(&self) -> Result<Value> {
        self.0.get(&["user", "me"]).await
    }

    pub async fn list_accounts(&self, cursor: Option<&str>, search: Option<&str>) -> Result<Value> {
        let request = self
            .0
            .request(Method::GET, &["user", "accounts"])?
            .query(&[("cursor", cursor), ("q", search)]);
        self.0.send_json(request, self.0.timeout, true).await
    }

    pub async fn history(
        &self,
        cursor: Option<&str>,
        search: Option<&str>,
        page_size: Option<u32>,
    ) -> Result<Value> {
        let request = self
            .0
            .request(Method::GET, &["history", "mailboxes"])?
            .query(&[("cursor", cursor), ("q", search)])
            .query(&[("page_size", page_size)]);
        self.0.send_json(request, self.0.timeout, true).await
    }

    pub async fn list_custom_domains(&self) -> Result<Value> {
        self.0.get(&["user", "domains"]).await
    }

    pub async fn add_custom_domain(&self, domain: &str) -> Result<Value> {
        self.0
            .change(
                Method::POST,
                &["user", "domains"],
                Some(&json!({ "domain": domain })),
            )
            .await
    }

    pub async fn verify_custom_domain(&self, id: &str) -> Result<Value> {
        self.0
            .change(Method::POST, &["user", "domains", id, "verify"], None)
            .await
    }

    pub async fn delete_custom_domain(&self, id: &str) -> Result<Value> {
        self.0
            .change(Method::DELETE, &["user", "domains", id], None)
            .await
    }
}
