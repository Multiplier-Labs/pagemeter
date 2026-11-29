// SPDX-License-Identifier: MIT OR Apache-2.0

//! Optional email delivery of invitation and password links (SPEC §9.2).
//! Links are always shown to copy as well; email is a convenience.

use lettre::message::Mailbox;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

pub struct Mailer {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    /// The instance's public URL, for links (never taken from requests).
    public_url: String,
}

impl std::fmt::Debug for Mailer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mailer")
            .field("from", &self.from.to_string())
            .finish_non_exhaustive()
    }
}

impl Mailer {
    /// `url` as `smtps://user:password@host:465` (implicit TLS) or
    /// `smtp://user:password@host:587?tls=required` (STARTTLS).
    pub fn new(url: &str, from: &str, public_url: &str) -> Result<Mailer, String> {
        let transport = AsyncSmtpTransport::<Tokio1Executor>::from_url(url)
            .map_err(|e| format!("invalid SMTP URL: {e}"))?
            .build();
        let from: Mailbox = from
            .parse()
            .map_err(|e| format!("invalid sender address: {e}"))?;
        Ok(Mailer {
            transport,
            from,
            public_url: public_url.trim_end_matches('/').to_string(),
        })
    }

    /// The full URL of a link path such as `/invite/<token>`.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.public_url)
    }

    /// Send a one-time link. `invite` selects the wording (new account or
    /// password).
    pub async fn send_link(&self, to: &str, path: &str, invite: bool) -> Result<(), String> {
        let to: Mailbox = to.parse().map_err(|e| format!("invalid recipient: {e}"))?;
        let url = self.url(path);
        let (subject, body) = if invite {
            (
                "You're invited to Pagemeter",
                format!(
                    "You've been invited to a Pagemeter analytics instance.\n\n\
                     Open this link within 72 hours to choose a password:\n\n{url}\n\n\
                     If you didn't expect this, ignore this email.\n"
                ),
            )
        } else {
            (
                "Set your Pagemeter password",
                format!(
                    "Open this link within 72 hours to set a new password for your Pagemeter account:\n\n{url}\n\n\
                     If you didn't ask for this, ignore this email; your password stays the same.\n"
                ),
            )
        };
        let msg = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .body(body)
            .map_err(|e| e.to_string())?;
        self.transport
            .send(msg)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
