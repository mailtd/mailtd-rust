use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};

use crate::{Client, Result};

/// A scoped token's access to private email testing.
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Read,
    Write,
    Admin,
}

/// Assignable roles. An invitation cannot transfer workspace ownership.
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Member,
    Admin,
}

/// API credentials. Save the secret at creation and keep it out of logs.
#[derive(Clone, Copy)]
pub struct Tokens<'a>(pub(crate) &'a Client);

impl Tokens<'_> {
    pub async fn list(&self) -> Result<Value> {
        self.0.get(&["tokens"]).await
    }

    pub async fn get(&self, id: &str) -> Result<Value> {
        self.0.get(&["tokens", id]).await
    }

    pub async fn create_personal(&self, name: &str) -> Result<Value> {
        self.0
            .change(
                Method::POST,
                &["tokens"],
                Some(&json!({ "name": name, "access_mode": "personal_full" })),
            )
            .await
    }

    pub async fn create_scoped(&self, name: &str, scope: Scope) -> Result<Value> {
        self.0
            .change(
                Method::POST,
                &["tokens"],
                Some(&json!({ "name": name, "access_mode": "catchall_scoped", "scope": scope })),
            )
            .await
    }

    pub async fn revoke(&self, id: &str) -> Result<Value> {
        self.0.change(Method::DELETE, &["tokens", id], None).await
    }
}

/// Teams, members, billing and usage for the current workspace.
#[derive(Clone, Copy)]
pub struct Workspace<'a>(pub(crate) &'a Client);

impl Workspace<'_> {
    pub async fn list_teams(&self) -> Result<Value> {
        self.0.get(&["teams"]).await
    }

    pub async fn list_members(&self) -> Result<Value> {
        self.0.get(&["team", "members"]).await
    }

    pub async fn invite_member(&self, email: &str, role: Role) -> Result<Value> {
        self.0
            .change(
                Method::POST,
                &["team", "members"],
                Some(&json!({ "email": email, "role": role })),
            )
            .await
    }

    pub async fn update_member_role(&self, id: &str, role: Role) -> Result<Value> {
        self.0
            .change(
                Method::PATCH,
                &["team", "members", id],
                Some(&json!({ "role": role })),
            )
            .await
    }

    pub async fn remove_member(&self, id: &str) -> Result<Value> {
        self.0
            .change(Method::DELETE, &["team", "members", id], None)
            .await
    }

    pub async fn plan(&self) -> Result<Value> {
        self.0.get(&["billing", "plan"]).await
    }

    pub async fn stats(&self, days: u32) -> Result<Value> {
        let request = self
            .0
            .request(Method::GET, &["team", "stats"])?
            .query(&[("days", days)]);
        self.0.send_json(request, self.0.timeout, true).await
    }
}

/// Routing rules for a single private domain.
#[derive(Clone, Copy)]
pub struct Rules<'a> {
    pub(crate) client: &'a Client,
    pub(crate) domain: &'a str,
}

impl Rules<'_> {
    pub async fn list(&self) -> Result<Value> {
        self.client.get(&["domains", self.domain, "rules"]).await
    }

    pub async fn get(&self, id: &str) -> Result<Value> {
        self.client
            .get(&["domains", self.domain, "rules", id])
            .await
    }

    pub async fn create(&self, rule: &Value) -> Result<Value> {
        self.client
            .change(Method::POST, &["domains", self.domain, "rules"], Some(rule))
            .await
    }

    pub async fn update(&self, id: &str, changes: &Value) -> Result<Value> {
        self.client
            .change(
                Method::PUT,
                &["domains", self.domain, "rules", id],
                Some(changes),
            )
            .await
    }

    pub async fn delete(&self, id: &str) -> Result<Value> {
        self.client
            .change(Method::DELETE, &["domains", self.domain, "rules", id], None)
            .await
    }

    pub async fn enable(&self, id: &str) -> Result<Value> {
        self.client
            .change(
                Method::POST,
                &["domains", self.domain, "rules", id, "enable"],
                None,
            )
            .await
    }

    pub async fn disable(&self, id: &str) -> Result<Value> {
        self.client
            .change(
                Method::POST,
                &["domains", self.domain, "rules", id, "disable"],
                None,
            )
            .await
    }

    pub async fn deliveries(&self, id: &str) -> Result<Value> {
        self.client
            .get(&["domains", self.domain, "rules", id, "deliveries"])
            .await
    }
}

/// Outgoing subscriptions and inbound delivery endpoints.
#[derive(Clone, Copy)]
pub struct Webhooks<'a>(pub(crate) &'a Client);

impl Webhooks<'_> {
    pub async fn list(&self) -> Result<Value> {
        self.0.get(&["webhooks"]).await
    }

    pub async fn get(&self, id: &str) -> Result<Value> {
        self.0.get(&["webhooks", id]).await
    }

    pub async fn create(&self, webhook: &Value) -> Result<Value> {
        self.0
            .change(Method::POST, &["webhooks"], Some(webhook))
            .await
    }

    /// Omit domain_id to preserve its binding, or set it to JSON null to clear it.
    pub async fn update(&self, id: &str, changes: &Value) -> Result<Value> {
        self.0
            .change(Method::PUT, &["webhooks", id], Some(changes))
            .await
    }

    pub async fn delete(&self, id: &str) -> Result<Value> {
        self.0.change(Method::DELETE, &["webhooks", id], None).await
    }

    pub async fn rotate_secret(&self, id: &str) -> Result<Value> {
        self.0
            .change(Method::POST, &["webhooks", id, "rotate"], None)
            .await
    }

    pub async fn enable(&self, id: &str) -> Result<Value> {
        self.0
            .change(Method::POST, &["webhooks", id, "enable"], None)
            .await
    }

    pub async fn disable(&self, id: &str) -> Result<Value> {
        self.0
            .change(Method::POST, &["webhooks", id, "disable"], None)
            .await
    }

    pub async fn test(&self, id: &str) -> Result<Value> {
        self.0
            .change(Method::POST, &["webhooks", id, "test"], None)
            .await
    }

    pub async fn deliveries(&self, id: &str) -> Result<Value> {
        self.0.get(&["webhooks", id, "deliveries"]).await
    }

    pub async fn list_inbound(&self) -> Result<Value> {
        self.0.get(&["inbound-endpoints"]).await
    }

    pub async fn get_inbound(&self, id: &str) -> Result<Value> {
        self.0.get(&["inbound-endpoints", id]).await
    }

    pub async fn create_inbound(&self, endpoint: &Value) -> Result<Value> {
        self.0
            .change(Method::POST, &["inbound-endpoints"], Some(endpoint))
            .await
    }

    pub async fn delete_inbound(&self, id: &str) -> Result<Value> {
        self.0
            .change(Method::DELETE, &["inbound-endpoints", id], None)
            .await
    }

    /// Pass None to let Mail.td generate the next secret.
    pub async fn rotate_inbound_secret(&self, id: &str, secret: Option<&str>) -> Result<Value> {
        let body = secret.map(|value| json!({ "signing_secret": value }));
        self.0
            .change(
                Method::POST,
                &["inbound-endpoints", id, "rotate"],
                body.as_ref(),
            )
            .await
    }
}
