use std::time::Duration;

use bytes::Bytes;
use reqwest::{Method, RequestBuilder, header};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{Client, Error, InboxStream, Message, PrivateMessage, Result, Rules};

/// Private testing domains and their inboxes.
#[derive(Clone, Copy)]
pub struct CatchAll<'a>(pub(crate) &'a Client);

#[derive(Deserialize)]
pub struct Domain {
    pub domain: String,
    pub domain_id: i64,
    pub status: String,
    pub is_hosted_subdomain: bool,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

#[derive(Deserialize)]
pub struct DomainList {
    pub domains: Vec<Domain>,
    pub max_custom_domains: i32,
    pub custom_domains_used: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DomainMode {
    Catchall,
    Mailbox,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    Ascending,
    Descending,
}

/// Cursor and offset pagination are mutually exclusive. A delete delay makes a read destructive.
#[derive(Default, Serialize)]
pub struct InboxQuery<'a> {
    pub cursor: Option<&'a str>,
    pub skip: Option<u32>,
    pub limit: Option<u32>,
    pub sort: Option<Sort>,
    pub decode_subject: Option<bool>,
    pub full: Option<bool>,
    pub tag: Option<&'a str>,
    #[serde(skip)]
    pub wait_seconds: Option<u8>,
    #[serde(rename = "delete")]
    pub delete_after: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
pub struct InboxPage {
    pub msgs: Vec<Message>,
    pub next_cursor: Option<String>,
    pub domain: String,
    pub to: String,
}

#[derive(Serialize)]
pub struct Email<'a> {
    pub from: &'a str,
    pub subject: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<&'a Value>,
}

impl<'a> Email<'a> {
    pub fn text(from: &'a str, subject: &'a str, text: &'a str) -> Self {
        Self {
            from,
            subject,
            text: Some(text),
            html: None,
            headers: None,
        }
    }
}

/// Only stored messages have an ID that can be fetched.
#[derive(Debug, PartialEq, Eq)]
pub enum Injection {
    Stored { id: String },
    Dropped,
}

impl<'a> CatchAll<'a> {
    pub async fn list_domains(&self) -> Result<DomainList> {
        self.0.get(&["domains"]).await
    }

    pub async fn active_hosted_domain(&self) -> Result<Option<Domain>> {
        let list = self.list_domains().await?;
        Ok(list
            .domains
            .into_iter()
            .find(|d| d.is_hosted_subdomain && d.status == "active"))
    }

    pub async fn get_domain(&self, domain: &str) -> Result<Domain> {
        self.0.get(&["domains", domain]).await
    }

    pub async fn create_domain(&self, domain: &str) -> Result<Domain> {
        let request = self
            .0
            .request(Method::POST, &["domains"])?
            .json(&json!({ "domain": domain }));
        self.0.send_json(request, self.0.timeout, false).await
    }

    pub async fn verify_domain(&self, domain: &str) -> Result<Value> {
        self.0
            .change(Method::POST, &["domains", domain, "verify"], None)
            .await
    }

    /// Switching modes can delete existing messages. Check the target mode first.
    pub async fn switch_domain_mode(&self, domain: &str, mode: DomainMode) -> Result<Value> {
        self.0
            .change(
                Method::POST,
                &["domains", domain, "switch-mode"],
                Some(&json!({ "target_mode": mode })),
            )
            .await
    }

    pub async fn delete_domain(&self, domain: &str) -> Result<Value> {
        self.0
            .change(Method::DELETE, &["domains", domain], None)
            .await
    }

    /// Use `private` to span domains and `*` to span inboxes.
    pub async fn list_messages(
        &self,
        domain: &str,
        inbox: &str,
        query: InboxQuery<'_>,
    ) -> Result<InboxPage> {
        if query.cursor.is_some() && query.skip.is_some() {
            return Err(Error::Invalid("use cursor or skip"));
        }
        let mut request = self
            .0
            .request(Method::GET, &["domains", domain, "inboxes", inbox])?
            .query(&query);
        let mut timeout = self.0.timeout;
        if let Some(seconds) = query.wait_seconds {
            if !(1..=60).contains(&seconds) {
                return Err(Error::Invalid("wait must be between 1 and 60 seconds"));
            }
            request = request.query(&[("wait", format!("{seconds}s"))]);
            timeout = timeout.max(Duration::from_secs(u64::from(seconds) + 10));
        }
        self.0
            .send_json(request, timeout, query.delete_after.is_none())
            .await
    }

    /// One server-side long poll. Existing mail can be returned immediately.
    pub async fn wait_for_email(
        &self,
        domain: &str,
        inbox: &str,
        seconds: u8,
    ) -> Result<Option<Message>> {
        let query = InboxQuery {
            limit: Some(1),
            wait_seconds: Some(seconds),
            ..Default::default()
        };
        Ok(self
            .list_messages(domain, inbox, query)
            .await?
            .msgs
            .into_iter()
            .next())
    }

    pub fn message(&self, domain: &'a str, id: &'a str) -> PrivateMessage<'a> {
        PrivateMessage {
            client: self.0,
            domain,
            id,
            inbox: None,
        }
    }

    pub fn inbox_message(
        &self,
        domain: &'a str,
        inbox: &'a str,
        id: &'a str,
    ) -> PrivateMessage<'a> {
        PrivateMessage {
            inbox: Some(inbox),
            ..self.message(domain, id)
        }
    }

    pub async fn inject_email(
        &self,
        domain: &str,
        inbox: &str,
        email: &Email<'_>,
    ) -> Result<Injection> {
        let request = self.inject_request(domain, inbox)?.json(email);
        self.inject(request).await
    }

    pub async fn inject_raw_email(
        &self,
        domain: &str,
        inbox: &str,
        source: impl Into<Bytes>,
    ) -> Result<Injection> {
        let request = self
            .inject_request(domain, inbox)?
            .header(header::CONTENT_TYPE, "message/rfc822")
            .body(source.into());
        self.inject(request).await
    }

    fn inject_request(&self, domain: &str, inbox: &str) -> Result<RequestBuilder> {
        if domain.eq_ignore_ascii_case("private") || inbox == "*" {
            return Err(Error::Invalid(
                "injection requires an exact domain and inbox",
            ));
        }
        self.0
            .request(Method::POST, &["domains", domain, "inboxes", inbox])
    }

    async fn inject(&self, request: RequestBuilder) -> Result<Injection> {
        #[derive(Deserialize)]
        struct Receipt {
            id: Option<String>,
            #[serde(default)]
            dropped: bool,
        }
        let receipt: Receipt = self.0.send_json(request, self.0.timeout, false).await?;
        match (receipt.dropped, receipt.id) {
            (true, None) => Ok(Injection::Dropped),
            (false, Some(id)) if !id.is_empty() => Ok(Injection::Stored { id }),
            _ => Err(Error::Protocol("inconsistent injection receipt")),
        }
    }

    pub async fn delete_inbox(&self, domain: &str, inbox: &str) -> Result<Value> {
        if inbox == "*" {
            return Err(Error::Invalid("use delete_all_inboxes explicitly"));
        }
        self.0
            .change(Method::DELETE, &["domains", domain, "inboxes", inbox], None)
            .await
    }

    pub async fn delete_all_inboxes(&self, domain: &str) -> Result<Value> {
        self.0
            .change(Method::DELETE, &["domains", domain, "inboxes"], None)
            .await
    }

    pub async fn stream_messages(&self, domain: &str, inbox: &str) -> Result<InboxStream> {
        InboxStream::open(self.0, domain, inbox).await
    }

    pub fn rules(&self, domain: &'a str) -> Rules<'a> {
        Rules {
            client: self.0,
            domain,
        }
    }

    /// Start a discard-only test. Zero uses the plan default.
    pub async fn start_load_test(&self, domain: &str, duration_minutes: u32) -> Result<Value> {
        self.0
            .change(
                Method::POST,
                &["domains", domain, "load-test", "start"],
                Some(&json!({ "duration_minutes": duration_minutes })),
            )
            .await
    }

    pub async fn load_test_status(&self, domain: &str) -> Result<Value> {
        self.0
            .get(&["domains", domain, "load-test", "status"])
            .await
    }

    /// Bind a stop to its original session to avoid stopping a later test.
    pub async fn stop_load_test(&self, domain: &str, session_id: &str) -> Result<Value> {
        if session_id.trim().is_empty() {
            return Err(Error::Invalid("missing session ID"));
        }
        let request = self
            .0
            .request(Method::POST, &["domains", domain, "load-test", "stop"])?
            .query(&[("session_id", session_id)]);
        self.0.send_json(request, self.0.timeout, false).await
    }
}
