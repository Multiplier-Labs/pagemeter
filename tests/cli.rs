// SPDX-License-Identifier: MIT OR Apache-2.0

//! The command line (SPEC §11.3), run as a binary against a temporary
//! database.

use std::process::{Command, Output};

struct Cli {
    dir: tempfile::TempDir,
}

impl Cli {
    fn new() -> Cli {
        Cli {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn run(&self, args: &[&str], password: Option<&str>) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pagemeter"));
        cmd.args(args)
            .env("PAGEMETER_DB", self.dir.path().join("cli.db"))
            .env("PAGEMETER_LOG", "warn")
            .env_remove("PAGEMETER_PASSWORD")
            .env_remove("PAGEMETER_URL");
        if let Some(p) = password {
            cmd.env("PAGEMETER_PASSWORD", p);
        }
        cmd.output().unwrap()
    }

    fn ok(&self, args: &[&str], password: Option<&str>) -> String {
        let out = self.run(args, password);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn fails(&self, args: &[&str], password: Option<&str>) -> String {
        let out = self.run(args, password);
        assert!(!out.status.success(), "{args:?} should fail");
        String::from_utf8(out.stderr).unwrap()
    }
}

const PW: &str = "correct horse battery staple";

#[test]
fn sites_users_and_tokens() {
    let c = Cli::new();
    assert!(c.ok(&["version"], None).starts_with("pagemeter "));

    c.ok(
        &[
            "site",
            "add",
            "blog",
            "--domain",
            "blog.example",
            "--timezone",
            "Europe/Tallinn",
        ],
        None,
    );
    assert!(
        c.fails(&["site", "add", "Bad Code", "--domain", "x.example"], None)
            .contains("site code")
    );
    assert!(
        c.fails(
            &[
                "site",
                "add",
                "tz",
                "--domain",
                "x.example",
                "--timezone",
                "Mars/Base"
            ],
            None
        )
        .contains("time zone")
    );
    let list: serde_json::Value =
        serde_json::from_str(&c.ok(&["site", "list", "--json"], None)).unwrap();
    assert_eq!(list[0]["code"], "blog");
    assert_eq!(list[0]["timezone"], "Europe/Tallinn");
    c.ok(
        &[
            "site",
            "edit",
            "blog",
            "--add-domain",
            "www.blog.example",
            "--retention",
            "12",
        ],
        None,
    );
    let list: serde_json::Value =
        serde_json::from_str(&c.ok(&["site", "list", "--json"], None)).unwrap();
    assert_eq!(
        list[0]["domains"],
        serde_json::json!(["blog.example", "www.blog.example"])
    );
    assert_eq!(list[0]["retention_months"], 12);

    // Passwords come from the environment (or a prompt), never arguments.
    c.ok(
        &["user", "add", "owner@example.com", "--role", "owner"],
        Some(PW),
    );
    assert!(
        c.fails(&["user", "add", "weak@example.com"], Some("password"))
            .contains("password")
    );
    let out = c.ok(
        &[
            "user",
            "add",
            "viewer@example.com",
            "--site",
            "blog",
            "--no-password",
            "--url",
            "https://stats.example.com/",
        ],
        None,
    );
    assert!(out.contains("https://stats.example.com/invite/"), "{out}");
    let out = c.ok(
        &[
            "user",
            "invite",
            "new@example.com",
            "--role",
            "admin",
            "--site",
            "blog",
        ],
        None,
    );
    assert!(out.contains("/invite/"), "{out}");
    let users: serde_json::Value =
        serde_json::from_str(&c.ok(&["user", "list", "--json"], None)).unwrap();
    assert_eq!(users.as_array().unwrap().len(), 2);
    assert_eq!(users[1]["email"], "viewer@example.com");
    assert_eq!(users[1]["sites"], serde_json::json!(["blog"]));
    assert_eq!(users[1]["has_password"], false);
    c.ok(&["user", "password", "viewer@example.com"], Some(PW));
    c.ok(&["user", "reset-2fa", "viewer@example.com"], None);
    assert!(
        c.fails(&["user", "delete", "owner@example.com", "--yes"], None)
            .contains("owner")
    );
    assert!(
        c.fails(&["user", "delete", "viewer@example.com"], None)
            .contains("--yes")
    );
    c.ok(&["user", "delete", "viewer@example.com", "--yes"], None);

    // Tokens are printed once, on stdout alone.
    let secret = c.ok(
        &[
            "token", "create", "--name", "ci", "--scope", "read", "--site", "blog",
        ],
        None,
    );
    let secret = secret.trim();
    assert!(secret.starts_with("pm_") && secret.len() > 40, "{secret}");
    let tokens: serde_json::Value =
        serde_json::from_str(&c.ok(&["token", "list", "--json"], None)).unwrap();
    let prefix = tokens[0]["prefix"].as_str().unwrap().to_string();
    assert!(secret.starts_with(&format!("pm_{prefix}_")));
    assert!(
        !c.ok(&["token", "list"], None).contains(secret),
        "secrets aren't listed"
    );
    assert!(
        c.fails(
            &[
                "token",
                "create",
                "--name",
                "x",
                "--scope",
                "write",
                "--all-sites"
            ],
            None
        )
        .contains("scope")
    );
    c.ok(&["token", "revoke", &format!("pm_{prefix}")], None);
    let tokens: serde_json::Value =
        serde_json::from_str(&c.ok(&["token", "list", "--json"], None)).unwrap();
    assert_eq!(tokens.as_array().unwrap().len(), 0);

    // Backup through SQLite's backup API.
    let dest = c.dir.path().join("copy.db");
    c.ok(&["backup", dest.to_str().unwrap()], None);
    assert!(
        c.fails(&["backup", dest.to_str().unwrap()], None)
            .contains("exists")
    );
    let copy = rusqlite::Connection::open(&dest).unwrap();
    let n: i64 = copy
        .query_row("SELECT count(*) FROM users", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);

    c.ok(&["site", "delete", "blog", "--yes"], None);
}
