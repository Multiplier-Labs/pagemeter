// SPDX-License-Identifier: MIT OR Apache-2.0

//! Invitation emails (SPEC §9.2) against a minimal in-process SMTP server.

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// Accept one SMTP session and return the message data.
async fn fake_smtp(listener: TcpListener) -> String {
    let (sock, _) = listener.accept().await.unwrap();
    let (r, mut w) = sock.into_split();
    let mut r = BufReader::new(r);
    w.write_all(b"220 fake ESMTP\r\n").await.unwrap();
    let mut data = String::new();
    let mut in_data = false;
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).await.unwrap() == 0 {
            break;
        }
        if in_data {
            if line == ".\r\n" {
                in_data = false;
                w.write_all(b"250 queued\r\n").await.unwrap();
            } else {
                data.push_str(&line);
            }
            continue;
        }
        let cmd = line.to_ascii_uppercase();
        if cmd.starts_with("EHLO") || cmd.starts_with("HELO") {
            w.write_all(b"250-fake\r\n250 8BITMIME\r\n").await.unwrap();
        } else if cmd.starts_with("DATA") {
            in_data = true;
            w.write_all(b"354 go ahead\r\n").await.unwrap();
        } else if cmd.starts_with("QUIT") {
            w.write_all(b"221 bye\r\n").await.unwrap();
            break;
        } else {
            w.write_all(b"250 ok\r\n").await.unwrap();
        }
    }
    data
}

#[tokio::test]
async fn sends_invitation_and_password_links() {
    for invite in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(fake_smtp(listener));
        let mailer = pagemeter::mail::Mailer::new(
            &format!("smtp://127.0.0.1:{port}"),
            "Pagemeter <stats@example.com>",
            "https://stats.example.com/",
        )
        .unwrap();
        mailer
            .send_link("new@example.com", "/invite/abc123", invite)
            .await
            .unwrap();
        let data = server.await.unwrap();
        assert!(data.contains("To: new@example.com"), "{data}");
        assert!(
            data.contains("From: Pagemeter <stats@example.com>"),
            "{data}"
        );
        assert!(
            data.contains("https://stats.example.com/invite/abc123"),
            "{data}"
        );
        let subject = if invite { "invited" } else { "password" };
        assert!(data.contains(subject), "{data}");
    }
    assert!(pagemeter::mail::Mailer::new("nope://x", "a@example.com", "https://x").is_err());
    // Unencrypted (or strippable STARTTLS) mail is only for a local server.
    for plain in [
        "smtp://user:pw@smtp.example.com:587",
        "smtp://user:pw@smtp.example.com:587?tls=opportunistic",
        "smtp://user:pw@smtp.example.com:587?tls=none",
        "smtp://203.0.113.5:25",
        "smtp://127.0.0.1.example.com:25",
    ] {
        assert!(
            pagemeter::mail::Mailer::new(plain, "a@example.com", "https://x").is_err(),
            "{plain}"
        );
    }
    for ok in [
        "smtp://user:pw@smtp.example.com:587?tls=required",
        "smtps://user:pw@smtp.example.com:465",
        "smtp://localhost:25",
        "smtp://127.0.0.1:25",
        "smtp://[::1]:25",
    ] {
        assert!(
            pagemeter::mail::Mailer::new(ok, "a@example.com", "https://x").is_ok(),
            "{ok}"
        );
    }
    assert!(
        pagemeter::mail::Mailer::new("smtp://localhost", "not an address", "https://x").is_err()
    );
}
