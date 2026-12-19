use bytes::Bytes;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{Client, Error, Result};

/// Common fields of mailbox messages, private messages and SSE notifications.
/// Additional fields such as `text_plain`, `text_body` and `attachments` retain their API names.
#[derive(Debug, Deserialize)]
pub struct Message {
    pub id: String,
    pub subject: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub domain: Option<String>,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

/// A reference to one private message. Creating the reference performs no network I/O.
#[derive(Clone, Copy)]
pub struct PrivateMessage<'a> {
    pub(crate) client: &'a Client,
    pub(crate) domain: &'a str,
    pub(crate) inbox: Option<&'a str>,
    pub(crate) id: &'a str,
}

impl<'a> PrivateMessage<'a> {
    fn path(&self, suffix: &[&'a str]) -> Vec<&'a str> {
        let mut path = Vec::with_capacity(6 + suffix.len());
        path.extend(["domains", self.domain]);
        if let Some(inbox) = self.inbox {
            path.extend(["inboxes", inbox]);
        }
        path.extend(["messages", self.id]);
        path.extend_from_slice(suffix);
        path
    }

    pub async fn get(&self) -> Result<Message> {
        self.client.get(&self.path(&[])).await
    }

    /// Schedule deletion after a successful read. Never automatically retried.
    pub async fn read_and_delete(&self, delay: &str) -> Result<Message> {
        if delay.trim().is_empty() {
            return Err(Error::Invalid("missing deletion delay"));
        }
        let request = self
            .client
            .request(Method::GET, &self.path(&[]))?
            .query(&[("delete", delay)]);
        self.client
            .send_json(request, self.client.timeout, false)
            .await
    }

    pub async fn headers(&self) -> Result<Value> {
        self.client.get(&self.path(&["headers"])).await
    }
    pub async fn links(&self) -> Result<Value> {
        self.client.get(&self.path(&["links"])).await
    }
    pub async fn links_full(&self) -> Result<Value> {
        self.client.get(&self.path(&["linksfull"])).await
    }
    pub async fn smtp_log(&self) -> Result<Value> {
        self.client.get(&self.path(&["smtplog"])).await
    }
    pub async fn attachments(&self) -> Result<Value> {
        self.client.get(&self.path(&["attachments"])).await
    }

    pub async fn download_attachment(&self, id: &str) -> Result<Bytes> {
        self.client
            .download(&self.path(&["attachments", id]), "*/*")
            .await
    }

    pub async fn raw(&self) -> Result<Bytes> {
        self.client
            .download(&self.path(&["raw"]), "message/rfc822")
            .await
    }

    pub async fn text(&self) -> Result<String> {
        self.body("text", "text/plain").await
    }
    pub async fn text_plain(&self) -> Result<String> {
        self.body("textplain", "text/plain").await
    }
    pub async fn text_html(&self) -> Result<String> {
        self.body("texthtml", "text/html").await
    }

    async fn body(&self, part: &str, mime: &'static str) -> Result<String> {
        let bytes = self.client.download(&self.path(&[part]), mime).await?;
        String::from_utf8(bytes.into()).map_err(|_| Error::Protocol("invalid UTF-8 body"))
    }

    pub async fn delete(&self) -> Result<Value> {
        self.client
            .change(Method::DELETE, &self.path(&[]), None)
            .await
    }
}
