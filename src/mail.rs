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

/// Mail carries the SMTP password and live one-time links, so plain SMTP
/// (or STARTTLS that a man in the middle can strip) is only allowed to a
/// server on this machine.
fn require_tls(url: &str) -> Result<(), String> {
    let u = url::Url::parse(url).map_err(|e| format!("invalid SMTP URL: {e}"))?;
    // The transport reads the first `tls` parameter and ignores the rest;
    // more than one would let this check and the transport disagree.
    let tls: Vec<_> = u.query_pairs().filter(|(k, _)| k == "tls").collect();
    if tls.len() > 1 {
        return Err("the SMTP URL has more than one tls parameter".into());
    }
    if u.scheme() != "smtp" {
        return Ok(());
    }
    let required = tls.first().is_some_and(|(_, v)| v == "required");
    // `smtp` isn't a special scheme to the URL parser, so an IP address
    // comes back as a plain host string.
    let local = u.host_str().is_some_and(|h| {
        let h = h.trim_start_matches('[').trim_end_matches(']');
        h.eq_ignore_ascii_case("localhost")
            || h.parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if required || local {
        Ok(())
    } else {
        Err(
            "the SMTP URL would send mail unencrypted: use smtps://host:465, or \
             smtp://host:587?tls=required for STARTTLS"
                .into(),
        )
    }
}

impl Mailer {
    /// `url` as `smtps://user:password@host:465` (implicit TLS) or
    /// `smtp://user:password@host:587?tls=required` (STARTTLS).
    pub fn new(url: &str, from: &str, public_url: &str) -> Result<Mailer, String> {
        require_tls(url)?;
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

    /// The full URL of a link path such as `/stats/invite/<token>`.
    pub fn url(&self, path: &str) -> String {
        crate::api::users::link_url(&self.public_url, path)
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

#[cfg(test)]
mod tests {
    use super::require_tls;

    #[test]
    fn remote_smtp_needs_exactly_one_required_tls() {
        assert!(require_tls("smtps://u:p@mail.example:465").is_ok());
        assert!(require_tls("smtp://u:p@mail.example:587?tls=required").is_ok());
        assert!(require_tls("smtp://localhost:25").is_ok());
        assert!(require_tls("smtp://[::1]:25").is_ok());
        assert!(require_tls("smtp://u:p@mail.example:587").is_err());
        assert!(require_tls("smtp://u:p@mail.example:587?tls=opportunistic").is_err());
        // The transport would use the first, opportunistic, value.
        assert!(require_tls("smtp://u:p@mail.example:587?tls=opportunistic&tls=required").is_err());
        assert!(require_tls("smtp://u:p@mail.example:587?tls=required&tls=required").is_err());
        assert!(require_tls("smtps://u:p@mail.example:465?tls=required&tls=wrapper").is_err());
    }
}
