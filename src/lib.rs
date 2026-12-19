#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod catch_all;
mod client;
mod error;
mod mailboxes;
mod management;
mod message;
mod quick;
mod stream;

pub use catch_all::{
    CatchAll, Domain, DomainList, DomainMode, Email, InboxPage, InboxQuery, Injection, Sort,
};
pub use client::{Client, Options};
pub use error::{ApiError, Error, Result};
pub use mailboxes::{Account, MailboxDomain, MailboxPage, MailboxSession, Mailboxes};
pub use management::{Role, Rules, Scope, Tokens, Webhooks, Workspace};
pub use message::{Message, PrivateMessage};
pub use quick::QuickMailbox;
pub use stream::InboxStream;
