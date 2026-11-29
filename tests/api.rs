// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end tests of the REST API (SPEC §4.5, §9.2, §10, §11.1): a real
//! server on a temporary database, driven over HTTP like the dashboard (a
//! cookie jar, `Origin` and `X-CSRF-Token`) and like API clients (bearer
//! tokens).

use std::collections::HashMap;
use std::time::Duration;

use pagemeter::auth::totp;
use pagemeter::config::ServeConfig;
use pagemeter::server::{self, Running};
use serde_json::{Value, json};

const PASSWORD: &str = "correct horse battery staple";
const CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

// ---------------------------------------------------------------------------
// Harness

struct Srv {
    _dir: tempfile::TempDir,
    db: std::path::PathBuf,
    running: Option<Running>,
    base: String,
    client: reqwest::Client,
}

#[derive(Debug)]
struct Resp {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Value,
}

impl Resp {
    fn header(&self, name: &str) -> String {
        self.headers
            .get_all(name)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[track_caller]
    fn expect(self, status: u16) -> Resp {
        assert_eq!(
            self.status, status,
            "unexpected status; body: {}",
            self.body
        );
        self
    }

    /// A problem-details response (RFC 9457).
    #[track_caller]
    fn problem(self, status: u16) -> Resp {
        assert_eq!(self.status, status, "body: {}", self.body);
        assert_eq!(
            self.header("content-type"),
            "application/problem+json",
            "{}",
            self.body
        );
        assert!(
            self.body["type"].as_str().is_some_and(|t| !t.is_empty()),
            "{}",
            self.body
        );
        assert!(self.body["title"].is_string(), "{}", self.body);
        assert_eq!(self.body["status"], status, "{}", self.body);
        self
    }
}

impl Srv {
    async fn start() -> Srv {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("api.db");
        let mut cfg = ServeConfig::new(db.clone());
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.trust_proxy = true;
        cfg.insecure_cookies = true;
        let running = server::start(cfg).await.unwrap();
        let base = format!("http://{}", running.addr);
        Srv {
            _dir: dir,
            db,
            running: Some(running),
            base,
            client: reqwest::Client::new(),
        }
    }

    fn running(&self) -> &Running {
        self.running.as_ref().unwrap()
    }

    fn setup_token(&self) -> String {
        std::fs::read_to_string(pagemeter::accounts::setup_token_path(&self.db))
            .unwrap()
            .trim()
            .to_string()
    }

    /// A browser with its own cookie jar and IP.
    fn browser(&self, ip: &str) -> Browser {
        Browser {
            base: self.base.clone(),
            client: self.client.clone(),
            cookies: HashMap::new(),
            csrf: None,
            ip: ip.to_string(),
            origin: true,
        }
    }

    /// Claim the instance; returns the owner's browser.
    async fn owner(&self) -> Browser {
        let mut b = self.browser("198.51.100.1");
        b.post(
            "/api/v1/auth/setup",
            json!({"setup_token": self.setup_token(), "email": "owner@example.com", "name": "Owner", "password": PASSWORD}),
        )
        .await
        .expect(201);
        b
    }

    async fn bearer(
        &self,
        token: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Resp {
        let mut req = self
            .client
            .request(method, format!("{}{path}", self.base))
            .header("authorization", format!("Bearer {token}"))
            .header("x-forwarded-for", "198.51.100.200");
        if let Some(b) = body {
            req = req
                .header("content-type", "application/json")
                .body((b).to_string());
        }
        to_resp(req.send().await.unwrap()).await
    }

    async fn anon(&self, method: reqwest::Method, path: &str) -> Resp {
        to_resp(
            self.client
                .request(method, format!("{}{path}", self.base))
                .send()
                .await
                .unwrap(),
        )
        .await
    }

    fn flush(&self) {
        assert!(self.running().ingestor.flush(Duration::from_secs(5)));
    }

    fn conn(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.db).unwrap()
    }

    async fn stop(mut self) {
        assert!(self.running.take().unwrap().stop().await);
    }
}

async fn to_resp(r: reqwest::Response) -> Resp {
    let status = r.status().as_u16();
    let headers = r.headers().clone();
    let text = r.text().await.unwrap();
    let body = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    };
    Resp {
        status,
        headers,
        body,
    }
}

struct Browser {
    base: String,
    client: reqwest::Client,
    cookies: HashMap<String, String>,
    csrf: Option<String>,
    ip: String,
    /// Send `Origin` (as a same-origin page would).
    origin: bool,
}

impl Browser {
    async fn send(
        &mut self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Resp {
        let mut req = self
            .client
            .request(method, format!("{}{path}", self.base))
            .header("x-forwarded-for", &self.ip)
            .header("user-agent", CHROME);
        if !self.cookies.is_empty() {
            let c: Vec<String> = self
                .cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            req = req.header("cookie", c.join("; "));
        }
        if self.origin {
            req = req.header("origin", &self.base);
        }
        if let Some(t) = &self.csrf {
            req = req.header("x-csrf-token", t);
        }
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        if let Some(b) = body {
            req = req
                .header("content-type", "application/json")
                .body((b).to_string());
        }
        let resp = to_resp(req.send().await.unwrap()).await;
        for sc in resp.headers.get_all("set-cookie") {
            let sc = sc.to_str().unwrap();
            let (kv, attrs) = sc.split_once(';').unwrap_or((sc, ""));
            let (k, v) = kv.split_once('=').unwrap();
            if attrs.contains("Max-Age=0") || v.is_empty() {
                self.cookies.remove(k);
            } else {
                self.cookies.insert(k.to_string(), v.to_string());
            }
        }
        if let Some(t) = resp.body.get("csrf_token").and_then(Value::as_str) {
            self.csrf = Some(t.to_string());
        }
        resp
    }

    async fn get(&mut self, path: &str) -> Resp {
        self.send(reqwest::Method::GET, path, None, &[]).await
    }
    async fn post(&mut self, path: &str, body: Value) -> Resp {
        self.send(reqwest::Method::POST, path, Some(body), &[])
            .await
    }
    async fn patch(&mut self, path: &str, body: Value) -> Resp {
        self.send(reqwest::Method::PATCH, path, Some(body), &[])
            .await
    }
    async fn delete(&mut self, path: &str) -> Resp {
        self.send(reqwest::Method::DELETE, path, None, &[]).await
    }

    async fn login(&mut self, email: &str, password: &str) -> Resp {
        self.post(
            "/api/v1/auth/login",
            json!({"email": email, "password": password}),
        )
        .await
    }

    async fn create_site(&mut self, code: &str, domain: &str) -> Resp {
        self.post(
            "/api/v1/sites",
            json!({"code": code, "domains": [domain], "timezone": "UTC"}),
        )
        .await
    }

    async fn token(
        &mut self,
        name: &str,
        scopes: &[&str],
        sites: &[&str],
        all_sites: bool,
    ) -> Resp {
        self.post(
            "/api/v1/tokens",
            json!({"name": name, "scopes": scopes, "sites": sites, "all_sites": all_sites}),
        )
        .await
    }

    /// Invite a user and accept the invitation in a fresh browser.
    async fn invite(
        &mut self,
        srv: &Srv,
        email: &str,
        role: &str,
        sites: &[&str],
        ip: &str,
    ) -> (Browser, i64) {
        let link = self
            .post(
                "/api/v1/invites",
                json!({"email": email, "role": role, "sites": sites}),
            )
            .await
            .expect(201);
        let token = link.body["token"].as_str().unwrap().to_string();
        assert_eq!(link.body["path"], format!("/invite/{token}"));
        let mut b = srv.browser(ip);
        let info = b
            .get(&format!("/api/v1/auth/invites/{token}"))
            .await
            .expect(200);
        assert_eq!(info.body["email"], email);
        assert_eq!(info.body["role"], role);
        assert_eq!(info.body["kind"], "invite");
        let me = b
            .post(
                &format!("/api/v1/auth/invites/{token}"),
                json!({"name": email, "password": PASSWORD}),
            )
            .await
            .expect(200);
        let id = me.body["user"]["id"].as_i64().unwrap();
        // The link is single-use.
        srv.browser("198.51.100.250")
            .get(&format!("/api/v1/auth/invites/{token}"))
            .await
            .problem(404);
        (b, id)
    }
}

/// TOTP codes for a secret, never reusing a step (each code is accepted
/// once; ±1 step is allowed).
struct Authenticator {
    secret: Vec<u8>,
    last: i64,
}

impl Authenticator {
    fn new(b32: &str) -> Authenticator {
        Authenticator {
            secret: totp::base32_decode(b32).unwrap(),
            last: i64::MIN,
        }
    }

    async fn code(&mut self) -> String {
        loop {
            let current = now() / totp::STEP;
            let step = (current - 1).max(self.last + 1);
            if step <= current + 1 {
                self.last = step;
                return format!("{:06}", totp::code_at(&self.secret, step));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

async fn enable_2fa(b: &mut Browser) -> (Authenticator, Vec<String>) {
    let setup = b.post("/api/v1/me/2fa/setup", json!({})).await.expect(200);
    let secret = setup.body["secret"].as_str().unwrap().to_string();
    assert!(
        setup.body["uri"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/")
    );
    let mut auth = Authenticator::new(&secret);
    // A wrong code while signed in is a validation error (422), not 401:
    // the session is fine and the dashboard must not sign the user out.
    b.post("/api/v1/me/2fa/enable", json!({"code": "000000x"}))
        .await
        .problem(422);
    let codes = b
        .post("/api/v1/me/2fa/enable", json!({"code": auth.code().await}))
        .await
        .expect(200);
    let codes: Vec<String> = codes.body["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    (auth, codes)
}

// ---------------------------------------------------------------------------
// 1. Setup

#[tokio::test]
async fn setup_claims_the_instance_once() {
    let srv = Srv::start().await;
    let mut b = srv.browser("198.51.100.10");
    let st = b.get("/api/v1/auth/status").await.expect(200);
    assert_eq!(st.body["setup_required"], true);
    assert_eq!(st.body["signed_in"], false);
    let token = srv.setup_token();
    assert_eq!(token.len(), 43);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(pagemeter::accounts::setup_token_path(&srv.db))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    b.post(
        "/api/v1/auth/setup",
        json!({"setup_token": "wrong", "email": "owner@example.com", "password": PASSWORD}),
    )
    .await
    .problem(401);
    b.post(
        "/api/v1/auth/setup",
        json!({"setup_token": token, "email": "owner@example.com", "password": "password1"}),
    )
    .await
    .problem(422);
    b.post(
        "/api/v1/auth/setup",
        json!({"setup_token": token, "email": "owner@example.com", "password": "1234567890"}),
    )
    .await
    .problem(422);
    b.post(
        "/api/v1/auth/setup",
        json!({"setup_token": token, "email": "nope", "password": PASSWORD}),
    )
    .await
    .problem(422);
    assert!(b.cookies.is_empty(), "no session from failed setups");

    let ok = b
        .post(
            "/api/v1/auth/setup",
            json!({"setup_token": token, "email": "owner@example.com", "name": "Owner", "password": PASSWORD}),
        )
        .await
        .expect(201);
    assert_eq!(ok.body["user"]["role"], "owner");
    assert!(ok.body["csrf_token"].is_string());
    let cookie = ok.header("set-cookie");
    assert!(cookie.starts_with("pm_session="), "{cookie}");
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("SameSite=Lax"), "{cookie}");
    assert!(cookie.contains("Path=/"), "{cookie}");
    assert!(
        !cookie.contains("Secure"),
        "insecure_cookies is on: {cookie}"
    );
    assert!(
        !pagemeter::accounts::setup_token_path(&srv.db).exists(),
        "token file deleted"
    );

    let st = b.get("/api/v1/auth/status").await.expect(200);
    assert_eq!(st.body["setup_required"], false);
    assert_eq!(st.body["signed_in"], true);
    let me = b.get("/api/v1/me").await.expect(200);
    assert_eq!(me.body["user"]["email"], "owner@example.com");

    // Claiming again fails, even with the old token.
    srv.browser("198.51.100.11")
        .post(
            "/api/v1/auth/setup",
            json!({"setup_token": token, "email": "evil@example.com", "password": PASSWORD}),
        )
        .await
        .problem(401);
    srv.stop().await;
}

#[tokio::test]
async fn secure_cookies_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("s.db");
    let mut cfg = ServeConfig::new(db.clone());
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    let running = server::start(cfg).await.unwrap();
    let token = std::fs::read_to_string(pagemeter::accounts::setup_token_path(&db)).unwrap();
    let resp = reqwest::Client::new()
        .post(format!("http://{}/api/v1/auth/setup", running.addr))
        .header("content-type", "application/json")
        .body(
            (json!({"setup_token": token.trim(), "email": "o@example.com", "password": PASSWORD}))
                .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    let cookie = resp.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(cookie.contains("; Secure"), "{cookie}");
    assert!(running.stop().await);
}

// ---------------------------------------------------------------------------
// 2. Login and logout, 3. CSRF

#[tokio::test]
async fn login_logout_and_rate_limits() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .post("/api/v1/auth/logout", json!({}))
        .await
        .expect(204);
    assert!(!owner.cookies.contains_key("pm_session"));
    owner.get("/api/v1/me").await.problem(401);

    let mut b = srv.browser("198.51.100.20");
    let wrong = b
        .login("owner@example.com", "wrong password!!")
        .await
        .problem(401);
    let unknown = b
        .login("nobody@example.com", "wrong password!!")
        .await
        .problem(401);
    assert_eq!(wrong.body, unknown.body, "no account enumeration");
    assert!(b.cookies.is_empty());

    let ok = b.login("OWNER@example.com", PASSWORD).await.expect(200);
    assert_eq!(ok.body["second_factor_required"], false);
    let old_cookie = b.cookies["pm_session"].clone();
    b.get("/api/v1/me").await.expect(200);
    b.post("/api/v1/auth/logout", json!({})).await.expect(204);
    // The old cookie no longer works, even if a client kept it.
    let mut replay = srv.browser("198.51.100.21");
    replay.cookies.insert("pm_session".into(), old_cookie);
    replay.get("/api/v1/me").await.problem(401);

    // Per IP and account: 10 attempts per 10 minutes.
    let mut attacker = srv.browser("198.51.100.22");
    let mut limited = None;
    for i in 0..12 {
        let r = attacker
            .login("owner@example.com", "not the password")
            .await;
        if r.status == 429 {
            limited = Some((i, r));
            break;
        }
        assert_eq!(r.status, 401);
    }
    let (i, r) = limited.expect("rate limited");
    assert_eq!(i, 10, "the 11th attempt is limited");
    let r = r.problem(429);
    assert!(r.header("retry-after").parse::<i64>().unwrap() > 0);
    // Even the right password is refused while limited.
    attacker
        .login("owner@example.com", PASSWORD)
        .await
        .problem(429);
    // Another IP isn't affected.
    srv.browser("198.51.100.23")
        .login("owner@example.com", PASSWORD)
        .await
        .expect(200);
    srv.stop().await;
}

#[tokio::test]
async fn csrf_and_same_origin_checks() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    let csrf = owner.csrf.take();
    owner
        .post("/api/v1/me/2fa/setup", json!({}))
        .await
        .problem(403);
    owner.csrf = Some("not-the-token".into());
    owner
        .post("/api/v1/me/2fa/setup", json!({}))
        .await
        .problem(403);
    owner.csrf = csrf;
    // Cross-site origin.
    owner
        .send(
            reqwest::Method::POST,
            "/api/v1/me/2fa/setup",
            Some(json!({})),
            &[("origin", "https://evil.example")],
        )
        .await;
    let mut cross = srv.browser("198.51.100.30");
    cross.cookies = owner.cookies.clone();
    cross.csrf = owner.csrf.clone();
    cross.origin = false;
    let r = cross
        .send(
            reqwest::Method::POST,
            "/api/v1/sites",
            Some(json!({"code": "x1", "domains": ["x.example"]})),
            &[("origin", "https://evil.example")],
        )
        .await;
    r.problem(403);
    let r = cross
        .send(
            reqwest::Method::POST,
            "/api/v1/sites",
            Some(json!({"code": "x1", "domains": ["x.example"]})),
            &[("sec-fetch-site", "cross-site")],
        )
        .await;
    r.problem(403);
    // No Origin at all (cookie only) is refused too.
    cross
        .send(
            reqwest::Method::POST,
            "/api/v1/sites",
            Some(json!({"code": "x1", "domains": ["x.example"]})),
            &[],
        )
        .await
        .problem(403);
    // Sec-Fetch-Site same-origin passes.
    cross
        .send(
            reqwest::Method::POST,
            "/api/v1/sites",
            Some(json!({"code": "x1", "domains": ["x.example"]})),
            &[("sec-fetch-site", "same-origin")],
        )
        .await
        .expect(201);
    // GETs need no CSRF token.
    cross.csrf = None;
    cross.get("/api/v1/sites").await.expect(200);

    // Bearer tokens need neither.
    let t = owner
        .token("admin", &["admin", "read"], &[], true)
        .await
        .expect(201);
    let secret = t.body["token"].as_str().unwrap();
    srv.bearer(
        secret,
        reqwest::Method::POST,
        "/api/v1/sites",
        Some(json!({"code": "x2", "domains": ["y.example"]})),
    )
    .await
    .expect(201);
    srv.stop().await;
}

// ---------------------------------------------------------------------------
// 4. Second factor

#[tokio::test]
async fn two_factor_authentication() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    let (mut auth, codes) = enable_2fa(&mut owner).await;
    assert_eq!(codes.len(), 10);
    let me = owner.get("/api/v1/me").await.expect(200);
    assert_eq!(me.body["user"]["totp_enabled"], true);
    assert_eq!(me.body["recovery_codes_left"], 10);
    owner
        .post("/api/v1/me/2fa/setup", json!({}))
        .await
        .problem(422);
    owner
        .post("/api/v1/auth/logout", json!({}))
        .await
        .expect(204);

    // Password alone leaves the session pending.
    let mut b = srv.browser("198.51.100.40");
    let r = b.login("owner@example.com", PASSWORD).await.expect(200);
    assert_eq!(r.body["second_factor_required"], true);
    let st = b.get("/api/v1/auth/status").await.expect(200);
    assert_eq!(st.body["signed_in"], false);
    assert_eq!(st.body["second_factor_required"], true);
    b.get("/api/v1/me").await.problem(401);
    b.get("/api/v1/sites").await.problem(401);
    b.post("/api/v1/auth/login/2fa", json!({"code": "123456"}))
        .await
        .problem(401);
    // Missing CSRF on the second step.
    let csrf = b.csrf.take();
    b.post("/api/v1/auth/login/2fa", json!({"code": auth.code().await}))
        .await
        .problem(403);
    b.csrf = csrf;
    let code = auth.code().await;
    b.post(
        "/api/v1/auth/login/2fa",
        json!({"code": code, "trust_browser": true}),
    )
    .await
    .expect(200);
    assert!(b.cookies.contains_key("pm_trusted"));
    b.get("/api/v1/me").await.expect(200);

    // The same code can't be used again.
    let mut c = srv.browser("198.51.100.41");
    c.login("owner@example.com", PASSWORD).await.expect(200);
    c.post("/api/v1/auth/login/2fa", json!({"code": code}))
        .await
        .problem(401);
    // A recovery code works once (any case, with or without the dash).
    let rc = codes[0].to_uppercase();
    c.post("/api/v1/auth/login/2fa", json!({"code": rc}))
        .await
        .expect(200);
    let me = c.get("/api/v1/me").await.expect(200);
    assert_eq!(me.body["recovery_codes_left"], 9);
    let mut d = srv.browser("198.51.100.42");
    d.login("owner@example.com", PASSWORD).await.expect(200);
    d.post("/api/v1/auth/login/2fa", json!({"code": codes[0]}))
        .await
        .problem(401);
    d.post(
        "/api/v1/auth/login/2fa",
        json!({"code": codes[1].replace('-', "")}),
    )
    .await
    .expect(200);

    // The trusted browser skips the second factor next time.
    b.post("/api/v1/auth/logout", json!({})).await.expect(204);
    let r = b.login("owner@example.com", PASSWORD).await.expect(200);
    assert_eq!(r.body["second_factor_required"], false);
    b.get("/api/v1/me").await.expect(200);
    let trusted = b.get("/api/v1/me/trusted-browsers").await.expect(200);
    let list = trusted.body.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["client"], "Chrome on Windows");
    let id = list[0]["id"].as_i64().unwrap();
    b.delete(&format!("/api/v1/me/trusted-browsers/{id}"))
        .await
        .expect(204);
    b.post("/api/v1/auth/logout", json!({})).await.expect(204);
    let r = b.login("owner@example.com", PASSWORD).await.expect(200);
    assert_eq!(r.body["second_factor_required"], true, "trust revoked");
    b.post("/api/v1/auth/login/2fa", json!({"code": auth.code().await}))
        .await
        .expect(200);

    // New recovery codes need the password.
    b.post(
        "/api/v1/me/2fa/recovery-codes",
        json!({"password": "wrong password!"}),
    )
    .await
    .problem(422);
    let fresh = b
        .post(
            "/api/v1/me/2fa/recovery-codes",
            json!({"password": PASSWORD}),
        )
        .await
        .expect(200);
    assert_eq!(fresh.body["recovery_codes"].as_array().unwrap().len(), 10);
    assert_eq!(b.get("/api/v1/me").await.body["recovery_codes_left"], 10);

    // Turning it off needs the password.
    b.post(
        "/api/v1/me/2fa/disable",
        json!({"password": "wrong password!"}),
    )
    .await
    .problem(422);
    b.post("/api/v1/me/2fa/disable", json!({"password": PASSWORD}))
        .await
        .expect(204);
    let mut e = srv.browser("198.51.100.43");
    let r = e.login("owner@example.com", PASSWORD).await.expect(200);
    assert_eq!(r.body["second_factor_required"], false);
    srv.stop().await;
}

#[tokio::test]
async fn second_factor_lockout_and_owner_reset() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .create_site("alpha", "alpha.example")
        .await
        .expect(201);
    let (mut viewer, viewer_id) = owner
        .invite(
            &srv,
            "viewer@example.com",
            "viewer",
            &["alpha"],
            "198.51.100.50",
        )
        .await;
    let (mut auth, _) = enable_2fa(&mut viewer).await;
    viewer
        .post("/api/v1/auth/logout", json!({}))
        .await
        .expect(204);

    let mut b = srv.browser("198.51.100.51");
    b.login("viewer@example.com", PASSWORD).await.expect(200);
    for _ in 0..4 {
        b.post("/api/v1/auth/login/2fa", json!({"code": "000000"}))
            .await
            .problem(401);
    }
    let locked = b
        .post("/api/v1/auth/login/2fa", json!({"code": "000000"}))
        .await
        .problem(429);
    assert!(locked.header("retry-after").parse::<i64>().unwrap() >= 60);
    // Locked: even the right code is refused, in a new attempt too.
    b.post("/api/v1/auth/login/2fa", json!({"code": auth.code().await}))
        .await
        .problem(429);
    let mut c = srv.browser("198.51.100.52");
    c.login("viewer@example.com", PASSWORD).await.expect(200);
    c.post("/api/v1/auth/login/2fa", json!({"code": auth.code().await}))
        .await
        .problem(429);

    // The owner turns the viewer's second factor off.
    owner
        .post(&format!("/api/v1/users/{viewer_id}/reset-2fa"), json!({}))
        .await
        .expect(204);
    let mut d = srv.browser("198.51.100.53");
    let r = d.login("viewer@example.com", PASSWORD).await.expect(200);
    assert_eq!(r.body["second_factor_required"], false);
    d.get("/api/v1/me").await.expect(200);
    // Only owners can do that.
    d.post(&format!("/api/v1/users/{viewer_id}/reset-2fa"), json!({}))
        .await
        .problem(403);
    srv.stop().await;
}

// ---------------------------------------------------------------------------
// 5. Sessions and passwords

#[tokio::test]
async fn sessions_and_password_changes() {
    let srv = Srv::start().await;
    let mut a = srv.owner().await;
    let mut b = srv.browser("198.51.100.60");
    b.login("owner@example.com", PASSWORD).await.expect(200);
    let mut c = srv.browser("198.51.100.61");
    c.login("owner@example.com", PASSWORD).await.expect(200);

    let list = a.get("/api/v1/me/sessions").await.expect(200);
    let list = list.body.as_array().unwrap().clone();
    assert_eq!(list.len(), 3);
    assert_eq!(list.iter().filter(|s| s["current"] == true).count(), 1);
    assert!(
        list.iter()
            .all(|s| s.get("csrf_token").is_none() && s.get("token_hash").is_none())
    );
    assert_eq!(list[0]["client"], "Chrome on Windows");

    // Revoke c's session from a.
    let c_id = c
        .get("/api/v1/me/sessions")
        .await
        .body
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == true)
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    a.delete(&format!("/api/v1/me/sessions/{c_id}"))
        .await
        .expect(204);
    c.get("/api/v1/me").await.problem(401);
    a.delete(&format!("/api/v1/me/sessions/{c_id}"))
        .await
        .problem(404);

    // Changing the password needs the current one and passes the policy.
    a.post(
        "/api/v1/me/password",
        json!({"current_password": "wrong password!", "new_password": "another good passphrase"}),
    )
    .await
    .problem(422);
    a.post(
        "/api/v1/me/password",
        json!({"current_password": PASSWORD, "new_password": "short"}),
    )
    .await
    .problem(422);
    a.post(
        "/api/v1/me/password",
        json!({"current_password": PASSWORD, "new_password": "qwertyuiop"}),
    )
    .await
    .problem(422);
    a.post(
        "/api/v1/me/password",
        json!({"current_password": PASSWORD, "new_password": "owner@example.com"}),
    )
    .await
    .problem(422);
    a.post(
        "/api/v1/me/password",
        json!({"current_password": PASSWORD, "new_password": "another good passphrase"}),
    )
    .await
    .expect(204);
    // Other sessions end; this one stays.
    b.get("/api/v1/me").await.problem(401);
    a.get("/api/v1/me").await.expect(200);
    assert_eq!(
        a.get("/api/v1/me/sessions")
            .await
            .body
            .as_array()
            .unwrap()
            .len(),
        1
    );
    srv.browser("198.51.100.62")
        .login("owner@example.com", PASSWORD)
        .await
        .problem(401);
    srv.browser("198.51.100.62")
        .login("owner@example.com", "another good passphrase")
        .await
        .expect(200);

    // Display name.
    let me = a
        .patch("/api/v1/me", json!({"name": "  New Name "}))
        .await
        .expect(200);
    assert_eq!(me.body["user"]["name"], "New Name");
    srv.stop().await;
}

// ---------------------------------------------------------------------------
// 6. Users and roles

#[tokio::test]
async fn users_roles_and_invitations() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .create_site("alpha", "alpha.example")
        .await
        .expect(201);
    owner.create_site("beta", "beta.example").await.expect(201);

    // Invitations: validation and listing.
    owner
        .post(
            "/api/v1/invites",
            json!({"email": "x@example.com", "role": "boss"}),
        )
        .await
        .problem(422);
    owner
        .post(
            "/api/v1/invites",
            json!({"email": "x@example.com", "role": "viewer", "sites": ["nope"]}),
        )
        .await
        .problem(422);
    owner
        .post(
            "/api/v1/invites",
            json!({"email": "owner@example.com", "role": "viewer"}),
        )
        .await
        .problem(409);
    let pending = owner
        .post(
            "/api/v1/invites",
            json!({"email": "later@example.com", "role": "viewer"}),
        )
        .await
        .expect(201);
    let invites = owner.get("/api/v1/invites").await.expect(200);
    let inv = invites.body.as_array().unwrap();
    assert_eq!(inv.len(), 1);
    assert!(inv[0].get("token").is_none() && inv[0].get("token_hash").is_none());
    let inv_id = inv[0]["id"].as_i64().unwrap();
    owner
        .delete(&format!("/api/v1/invites/{inv_id}"))
        .await
        .expect(204);
    let t = pending.body["token"].as_str().unwrap();
    srv.browser("198.51.100.79")
        .get(&format!("/api/v1/auth/invites/{t}"))
        .await
        .problem(404);

    let (mut viewer, viewer_id) = owner
        .invite(
            &srv,
            "viewer@example.com",
            "viewer",
            &["alpha"],
            "198.51.100.70",
        )
        .await;
    let me = viewer.get("/api/v1/me").await.expect(200);
    assert_eq!(me.body["user"]["role"], "viewer");
    assert_eq!(me.body["user"]["sites"], json!(["alpha"]));

    // Viewer: only granted sites, read-only.
    let sites = viewer.get("/api/v1/sites").await.expect(200);
    let codes: Vec<&str> = sites
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, vec!["alpha"]);
    assert!(
        sites.body[0].get("settings").is_none(),
        "viewers don't see settings"
    );
    viewer.get("/api/v1/sites/beta").await.problem(404);
    viewer.get("/api/v1/sites/beta/summary").await.problem(404);
    viewer.get("/api/v1/sites/alpha/summary").await.expect(200);
    viewer
        .patch("/api/v1/sites/alpha", json!({"name": "x"}))
        .await
        .problem(403);
    viewer.delete("/api/v1/sites/alpha").await.problem(403);
    viewer
        .create_site("mine", "mine.example")
        .await
        .problem(403);
    viewer
        .token("t", &["admin"], &["alpha"], false)
        .await
        .problem(403);
    viewer
        .token("t", &["count"], &["alpha"], false)
        .await
        .problem(403);
    viewer
        .token("t", &["read"], &["beta"], false)
        .await
        .problem(403);
    let rt = viewer
        .token("t", &["read"], &["alpha"], false)
        .await
        .expect(201);
    let secret = rt.body["token"].as_str().unwrap().to_string();
    srv.bearer(
        &secret,
        reqwest::Method::GET,
        "/api/v1/sites/alpha/summary",
        None,
    )
    .await
    .expect(200);
    srv.bearer(
        &secret,
        reqwest::Method::GET,
        "/api/v1/sites/beta/summary",
        None,
    )
    .await
    .problem(404);
    viewer.get("/api/v1/users").await.problem(403);
    viewer
        .post(
            "/api/v1/invites",
            json!({"email": "y@example.com", "role": "owner"}),
        )
        .await
        .problem(403);

    // Admin: manages granted sites only.
    let (mut admin, admin_id) = owner
        .invite(
            &srv,
            "admin@example.com",
            "admin",
            &["alpha"],
            "198.51.100.71",
        )
        .await;
    let site = admin.get("/api/v1/sites/alpha").await.expect(200);
    assert!(site.body["settings"].is_object(), "admins see settings");
    admin
        .patch("/api/v1/sites/alpha", json!({"name": "Alpha"}))
        .await
        .expect(200);
    admin
        .patch("/api/v1/sites/beta", json!({"name": "Beta"}))
        .await
        .problem(404);
    admin
        .create_site("gamma", "gamma.example")
        .await
        .expect(201);
    let me = admin.get("/api/v1/me").await.expect(200);
    assert_eq!(
        me.body["user"]["sites"],
        json!(["alpha", "gamma"]),
        "creator gets access"
    );
    admin.get("/api/v1/users").await.problem(403);

    // Owner: list, change role and sites.
    let users = owner.get("/api/v1/users").await.expect(200);
    assert_eq!(users.body.as_array().unwrap().len(), 3);
    assert!(
        users
            .body
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u.get("password_hash").is_none())
    );
    let u = owner
        .patch(
            &format!("/api/v1/users/{viewer_id}"),
            json!({"sites": ["alpha", "beta"]}),
        )
        .await
        .expect(200);
    assert_eq!(u.body["sites"], json!(["alpha", "beta"]));
    viewer.get("/api/v1/sites/beta").await.expect(200);
    owner
        .patch(
            &format!("/api/v1/users/{viewer_id}"),
            json!({"role": "nope"}),
        )
        .await
        .problem(422);

    // The last owner can't be demoted or deleted.
    let owner_id = owner.get("/api/v1/me").await.body["user"]["id"]
        .as_i64()
        .unwrap();
    owner
        .patch(
            &format!("/api/v1/users/{owner_id}"),
            json!({"role": "admin"}),
        )
        .await
        .problem(409);
    owner
        .delete(&format!("/api/v1/users/{owner_id}"))
        .await
        .problem(409);
    // With a second owner it's fine.
    owner
        .patch(
            &format!("/api/v1/users/{admin_id}"),
            json!({"role": "owner"}),
        )
        .await
        .expect(200);
    admin.get("/api/v1/users").await.expect(200);
    admin
        .patch(
            &format!("/api/v1/users/{admin_id}"),
            json!({"role": "admin"}),
        )
        .await
        .expect(200);

    // Password link for an existing user: ends their sessions.
    let link = owner
        .post(
            &format!("/api/v1/users/{viewer_id}/password-link"),
            json!({}),
        )
        .await
        .expect(201);
    let token = link.body["token"].as_str().unwrap().to_string();
    let mut fresh = srv.browser("198.51.100.72");
    let info = fresh
        .get(&format!("/api/v1/auth/invites/{token}"))
        .await
        .expect(200);
    assert_eq!(info.body["kind"], "password");
    assert_eq!(info.body["email"], "viewer@example.com");
    fresh
        .post(
            &format!("/api/v1/auth/invites/{token}"),
            json!({"password": "password"}),
        )
        .await
        .problem(422);
    fresh
        .post(
            &format!("/api/v1/auth/invites/{token}"),
            json!({"password": "a brand new passphrase"}),
        )
        .await
        .expect(200);
    fresh.get("/api/v1/me").await.expect(200);
    viewer.get("/api/v1/me").await.problem(401);
    srv.browser("198.51.100.73")
        .login("viewer@example.com", "a brand new passphrase")
        .await
        .expect(200);
    fresh
        .post(
            &format!("/api/v1/auth/invites/{token}"),
            json!({"password": "yet another passphrase"}),
        )
        .await
        .problem(401);

    // Deleting a user ends their access.
    owner
        .delete(&format!("/api/v1/users/{viewer_id}"))
        .await
        .expect(204);
    fresh.get("/api/v1/me").await.problem(401);
    srv.bearer(&secret, reqwest::Method::GET, "/api/v1/sites", None)
        .await
        .problem(401);
    owner
        .delete(&format!("/api/v1/users/{viewer_id}"))
        .await
        .problem(404);
    srv.stop().await;
}

// ---------------------------------------------------------------------------
// 7. Sites

#[tokio::test]
async fn sites_api() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    let created = owner
        .post(
            "/api/v1/sites",
            json!({"code": "alpha", "name": "Alpha", "domains": ["alpha.example"], "timezone": "Europe/Tallinn",
                   "excluded_paths": ["/admin/*"], "retention_months": 12}),
        )
        .await
        .expect(201);
    assert_eq!(created.body["code"], "alpha");
    assert_eq!(created.body["timezone"], "Europe/Tallinn");
    assert_eq!(
        created.body["settings"]["excluded_paths"],
        json!(["/admin/*"])
    );
    assert_eq!(created.body["settings"]["retention_months"], 12);
    assert_eq!(created.body["first_data"], Value::Null);

    owner
        .create_site("alpha", "other.example")
        .await
        .problem(409);
    owner
        .post(
            "/api/v1/sites",
            json!({"code": "Bad Code", "domains": ["x.example"]}),
        )
        .await
        .problem(422);
    owner
        .post(
            "/api/v1/sites",
            json!({"code": "tz", "domains": ["x.example"], "timezone": "Mars/Base"}),
        )
        .await
        .problem(422);
    owner
        .post("/api/v1/sites", json!({"code": "nodomain", "domains": []}))
        .await
        .problem(422);
    owner
        .post(
            "/api/v1/sites",
            json!({"code": "ret", "domains": ["r.example"], "retention_months": 7}),
        )
        .await
        .problem(422);
    owner
        .post("/api/v1/sites", json!({"code": 5}))
        .await
        .problem(400);

    // Domains are replaced, keeping ones in both lists.
    let s = owner
        .patch(
            "/api/v1/sites/alpha",
            json!({"domains": ["alpha.example", "www.alpha.example"]}),
        )
        .await
        .expect(200);
    assert_eq!(
        s.body["domains"],
        json!(["alpha.example", "www.alpha.example"])
    );
    let s = owner
        .patch(
            "/api/v1/sites/alpha",
            json!({"domains": ["WWW.alpha.example"]}),
        )
        .await
        .expect(200);
    assert_eq!(s.body["domains"], json!(["www.alpha.example"]));
    owner
        .patch("/api/v1/sites/alpha", json!({"domains": []}))
        .await
        .problem(422);

    // Ignored IPs are replaced too.
    let s = owner
        .patch(
            "/api/v1/sites/alpha",
            json!({"ignored_ips": ["192.0.2.1", "203.0.113.0/24"]}),
        )
        .await
        .expect(200);
    assert_eq!(
        s.body["settings"]["ignored_ips"],
        json!(["192.0.2.1/32", "203.0.113.0/24"])
    );
    let s = owner
        .patch("/api/v1/sites/alpha", json!({"ignored_ips": ["192.0.2.1"]}))
        .await
        .expect(200);
    assert_eq!(s.body["settings"]["ignored_ips"], json!(["192.0.2.1/32"]));
    owner
        .patch("/api/v1/sites/alpha", json!({"ignored_ips": ["not an ip"]}))
        .await
        .problem(422);

    // Retention: absent keeps it, null clears it.
    let s = owner
        .patch("/api/v1/sites/alpha", json!({"name": "Alpha 2"}))
        .await
        .expect(200);
    assert_eq!(s.body["settings"]["retention_months"], 12);
    assert_eq!(s.body["name"], "Alpha 2");
    let s = owner
        .patch("/api/v1/sites/alpha", json!({"retention_months": null}))
        .await
        .expect(200);
    assert_eq!(s.body["settings"]["retention_months"], Value::Null);
    owner
        .patch("/api/v1/sites/alpha", json!({"timezone": "Nowhere/Land"}))
        .await
        .problem(422);
    let s = owner
        .patch(
            "/api/v1/sites/alpha",
            json!({"enabled": false, "honour_gpc": true, "strip_params": ["ref"]}),
        )
        .await
        .expect(200);
    assert_eq!(s.body["enabled"], false);
    assert_eq!(s.body["settings"]["honour_gpc"], true);
    assert_eq!(s.body["settings"]["strip_params"], json!(["ref"]));

    let list = owner.get("/api/v1/sites").await.expect(200);
    assert_eq!(list.body.as_array().unwrap().len(), 1);
    owner.get("/api/v1/sites/nope").await.problem(404);
    owner
        .patch("/api/v1/sites/nope", json!({}))
        .await
        .problem(404);
    owner.delete("/api/v1/sites/alpha").await.expect(204);
    owner.get("/api/v1/sites/alpha").await.problem(404);
    owner.delete("/api/v1/sites/alpha").await.problem(404);
    srv.stop().await;
}

// ---------------------------------------------------------------------------
// 8. Tokens

#[tokio::test]
async fn api_tokens() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .create_site("alpha", "alpha.example")
        .await
        .expect(201);
    owner.create_site("beta", "beta.example").await.expect(201);

    owner
        .token("x", &["superuser"], &["alpha"], false)
        .await
        .problem(422);
    owner.token("x", &[], &["alpha"], false).await.problem(422);
    owner
        .token("", &["read"], &["alpha"], false)
        .await
        .problem(422);
    owner.token("x", &["read"], &[], false).await.problem(422);
    owner
        .token("x", &["read"], &["nope"], false)
        .await
        .problem(422);
    owner
        .post(
            "/api/v1/tokens",
            json!({"name": "x", "scopes": ["read"], "all_sites": true, "expires_at": now() - 10}),
        )
        .await
        .problem(422);

    let read = owner
        .token("reader", &["read"], &["alpha"], false)
        .await
        .expect(201);
    let read_secret = read.body["token"].as_str().unwrap().to_string();
    assert!(read_secret.starts_with("pm_"));
    assert_eq!(read.body["prefix"], read_secret[3..11]);
    assert_eq!(read.body["scopes"], json!(["read"]));
    assert_eq!(read.body["sites"], json!(["alpha"]));
    assert_eq!(read.body["last_used_at"], Value::Null);

    // Read scope: stats yes, changes no.
    let get = reqwest::Method::GET;
    srv.bearer(
        &read_secret,
        get.clone(),
        "/api/v1/sites/alpha/summary",
        None,
    )
    .await
    .expect(200);
    srv.bearer(
        &read_secret,
        get.clone(),
        "/api/v1/sites/beta/summary",
        None,
    )
    .await
    .problem(404);
    let list = srv
        .bearer(&read_secret, get.clone(), "/api/v1/sites", None)
        .await
        .expect(200);
    assert_eq!(list.body.as_array().unwrap().len(), 1);
    srv.bearer(
        &read_secret,
        reqwest::Method::POST,
        "/api/v1/sites",
        Some(json!({"code": "z1", "domains": ["z.example"]})),
    )
    .await
    .problem(403);
    srv.bearer(
        &read_secret,
        reqwest::Method::PATCH,
        "/api/v1/sites/alpha",
        Some(json!({"name": "x"})),
    )
    .await
    .problem(403);
    srv.bearer(&read_secret, get.clone(), "/api/v1/tokens", None)
        .await
        .problem(403);
    srv.bearer(&read_secret, get.clone(), "/api/v1/me", None)
        .await
        .problem(403);
    srv.bearer(&read_secret, get.clone(), "/api/v1/users", None)
        .await
        .problem(403);

    // Listing never shows secrets; last use is recorded.
    let tokens = owner.get("/api/v1/tokens").await.expect(200);
    let t = &tokens.body.as_array().unwrap()[0];
    assert!(t.get("token").is_none() && t.get("token_hash").is_none());
    assert!(!tokens.body.to_string().contains(&read_secret[11..]));
    assert!(t["last_used_at"].as_i64().is_some(), "{t}");

    // Admin token restricted to a site can't create sites; all-sites can.
    let a = owner
        .token("admin-alpha", &["admin", "read"], &["alpha"], false)
        .await
        .expect(201);
    let a_secret = a.body["token"].as_str().unwrap().to_string();
    srv.bearer(
        &a_secret,
        reqwest::Method::POST,
        "/api/v1/sites",
        Some(json!({"code": "z2", "domains": ["z.example"]})),
    )
    .await
    .problem(403);
    srv.bearer(
        &a_secret,
        reqwest::Method::PATCH,
        "/api/v1/sites/alpha",
        Some(json!({"name": "A"})),
    )
    .await
    .expect(200);
    srv.bearer(
        &a_secret,
        reqwest::Method::PATCH,
        "/api/v1/sites/beta",
        Some(json!({"name": "B"})),
    )
    .await
    .problem(404);
    let all = owner
        .token("admin-all", &["admin"], &[], true)
        .await
        .expect(201);
    let all_secret = all.body["token"].as_str().unwrap().to_string();
    srv.bearer(
        &all_secret,
        reqwest::Method::POST,
        "/api/v1/sites",
        Some(json!({"code": "z3", "domains": ["z.example"]})),
    )
    .await
    .expect(201);
    // An admin-only token can manage but not read stats.
    srv.bearer(
        &all_secret,
        get.clone(),
        "/api/v1/sites/alpha/summary",
        None,
    )
    .await
    .problem(403);

    // No escalation through tokens.
    let post = reqwest::Method::POST;
    let mk = |scopes: Value, sites: Value, all_sites: bool| json!({"name": "child", "scopes": scopes, "sites": sites, "all_sites": all_sites});
    srv.bearer(
        &a_secret,
        post.clone(),
        "/api/v1/tokens",
        Some(mk(json!(["count"]), json!(["alpha"]), false)),
    )
    .await
    .problem(403);
    srv.bearer(
        &a_secret,
        post.clone(),
        "/api/v1/tokens",
        Some(mk(json!(["read"]), json!(["beta"]), false)),
    )
    .await
    .problem(403);
    srv.bearer(
        &a_secret,
        post.clone(),
        "/api/v1/tokens",
        Some(mk(json!(["read"]), json!([]), true)),
    )
    .await
    .problem(403);
    let child = srv
        .bearer(
            &a_secret,
            post.clone(),
            "/api/v1/tokens",
            Some(mk(json!(["read"]), json!(["alpha"]), false)),
        )
        .await
        .expect(201);
    let child_secret = child.body["token"].as_str().unwrap().to_string();
    srv.bearer(
        &child_secret,
        get.clone(),
        "/api/v1/sites/alpha/summary",
        None,
    )
    .await
    .expect(200);
    let listed = srv
        .bearer(&a_secret, get.clone(), "/api/v1/tokens", None)
        .await
        .expect(200);
    assert!(
        listed
            .body
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "child")
    );

    // Revoked → 401.
    let id = read.body["id"].as_i64().unwrap();
    owner
        .delete(&format!("/api/v1/tokens/{id}"))
        .await
        .expect(204);
    srv.bearer(&read_secret, get.clone(), "/api/v1/sites", None)
        .await
        .problem(401);
    owner
        .delete(&format!("/api/v1/tokens/{id}"))
        .await
        .problem(404);

    // Expired → 401.
    let exp = owner
        .post("/api/v1/tokens", json!({"name": "soon", "scopes": ["read"], "all_sites": true, "expires_at": now() + 3600}))
        .await
        .expect(201);
    let exp_secret = exp.body["token"].as_str().unwrap().to_string();
    srv.bearer(&exp_secret, get.clone(), "/api/v1/sites", None)
        .await
        .expect(200);
    // An expiring admin token can't mint a token that outlives it.
    let exp_admin = owner
        .post("/api/v1/tokens", json!({"name": "soon-admin", "scopes": ["admin", "read"], "all_sites": true, "expires_at": now() + 3600}))
        .await
        .expect(201);
    let exp_admin = exp_admin.body["token"].as_str().unwrap().to_string();
    for expires_at in [Value::Null, json!(now() + 7200)] {
        srv.bearer(
            &exp_admin,
            reqwest::Method::POST,
            "/api/v1/tokens",
            Some(json!({"name": "forever", "scopes": ["read"], "all_sites": true, "expires_at": expires_at})),
        )
        .await
        .problem(422);
    }
    srv.bearer(
        &exp_admin,
        reqwest::Method::POST,
        "/api/v1/tokens",
        Some(json!({"name": "shorter", "scopes": ["read"], "all_sites": true, "expires_at": now() + 600})),
    )
    .await
    .expect(201);
    srv.conn()
        .execute(
            "UPDATE api_tokens SET expires_at = ? WHERE id = ?",
            [now() - 1, exp.body["id"].as_i64().unwrap()],
        )
        .unwrap();
    srv.bearer(&exp_secret, get.clone(), "/api/v1/sites", None)
        .await
        .problem(401);

    // Garbage and tampered tokens → 401.
    srv.bearer("garbage", get.clone(), "/api/v1/sites", None)
        .await
        .problem(401);
    let mut tampered = all_secret.clone();
    tampered.pop();
    tampered.push(if all_secret.ends_with('A') { 'B' } else { 'A' });
    srv.bearer(&tampered, get.clone(), "/api/v1/sites", None)
        .await
        .problem(401);
    srv.anon(get.clone(), "/api/v1/sites").await.problem(401);

    // A token of a deleted user stops working.
    let (mut admin, admin_id) = owner
        .invite(
            &srv,
            "admin@example.com",
            "admin",
            &["alpha"],
            "198.51.100.80",
        )
        .await;
    let at = admin
        .token("mine", &["read"], &["alpha"], false)
        .await
        .expect(201);
    let at_secret = at.body["token"].as_str().unwrap().to_string();
    srv.bearer(&at_secret, get.clone(), "/api/v1/sites/alpha/summary", None)
        .await
        .expect(200);
    // An admin sees only their own tokens.
    let mine = admin.get("/api/v1/tokens").await.expect(200);
    assert_eq!(mine.body.as_array().unwrap().len(), 1);
    // A token is limited by its creator's current access.
    owner
        .patch(&format!("/api/v1/users/{admin_id}"), json!({"sites": []}))
        .await
        .expect(200);
    srv.bearer(&at_secret, get.clone(), "/api/v1/sites/alpha/summary", None)
        .await
        .problem(404);
    owner
        .delete(&format!("/api/v1/users/{admin_id}"))
        .await
        .expect(204);
    srv.bearer(&at_secret, get.clone(), "/api/v1/sites", None)
        .await
        .problem(401);
    srv.stop().await;
}

// ---------------------------------------------------------------------------
// 9. Statistics over HTTP

async fn send_hit(srv: &Srv, ip: &str, body: Value) {
    let r = srv
        .client
        .post(format!("{}/api/event", srv.base))
        .header("content-type", "text/plain")
        .header("user-agent", CHROME)
        .header("x-forwarded-for", ip)
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
}

#[tokio::test]
async fn statistics_endpoints() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .create_site("alpha", "alpha.example")
        .await
        .expect(201);
    for (i, (path, referrer)) in [
        ("/", "https://www.google.com/"),
        ("/docs", "https://news.ycombinator.com/"),
        ("/docs/install", ""),
        ("/pricing?utm_source=newsletter&utm_medium=email", ""),
    ]
    .iter()
    .enumerate()
    {
        send_hit(
            &srv,
            &format!("203.0.113.{}", i + 10),
            json!({"s": "alpha", "k": "pv", "u": format!("https://alpha.example{path}"), "r": referrer, "w": 1440, "l": "en"}),
        )
        .await;
    }
    send_hit(
        &srv,
        "203.0.113.10",
        json!({"s": "alpha", "k": "ev", "n": "signup", "u": "https://alpha.example/"}),
    )
    .await;
    srv.flush();

    let s = owner
        .get("/api/v1/sites/alpha/summary?period=today")
        .await
        .expect(200);
    assert_eq!(s.body["summary"]["pageviews"]["value"], 4.0, "{}", s.body);
    assert_eq!(s.body["summary"]["visitors"]["value"], 4.0);
    assert_eq!(s.body["summary"]["events"]["value"], 1.0);
    assert_eq!(s.body["period"]["in_progress"], true);
    assert_eq!(s.body["period"]["timezone"], "UTC");
    assert!(s.body["period"]["compare_start"].is_string());
    let today = s.body["period"]["start"].as_str().unwrap().to_string();

    let s = owner
        .get("/api/v1/sites/alpha/summary?period=7d&compare=none")
        .await
        .expect(200);
    assert_eq!(s.body["period"]["compare_start"], Value::Null);
    assert_eq!(s.body["summary"]["pageviews"]["previous"], Value::Null);
    let s = owner
        .get(&format!(
            "/api/v1/sites/alpha/summary?start={today}&end={today}&compare=year"
        ))
        .await
        .expect(200);
    assert_eq!(s.body["summary"]["pageviews"]["value"], 4.0);
    owner
        .get("/api/v1/sites/alpha/summary?start=2026-01-01")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/summary?period=forever")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/summary?compare=sometimes")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/summary?start=2026-02-01&end=2026-01-01")
        .await
        .problem(400);

    // Filters: repeated, OR'd values, bad ones.
    let s = owner
        .get("/api/v1/sites/alpha/summary?period=today&filter=page:contains:docs&filter=channel:is:social|direct")
        .await
        .expect(200);
    assert_eq!(s.body["summary"]["pageviews"]["value"], 2.0, "{}", s.body);
    assert_eq!(
        s.body["filters"],
        json!(["page:contains:docs", "channel:is:social|direct"])
    );
    let s = owner
        .get("/api/v1/sites/alpha/summary?period=today&filter=page:is:/docs*")
        .await
        .expect(200);
    assert_eq!(s.body["summary"]["pageviews"]["value"], 2.0);
    let bad = owner
        .get("/api/v1/sites/alpha/summary?filter=colour:is:red")
        .await
        .problem(400);
    assert!(bad.body["detail"].as_str().unwrap().contains("colour"));
    owner
        .get("/api/v1/sites/alpha/summary?filter=page:like:x")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/summary?filter=page")
        .await
        .problem(400);

    // Time series.
    let ts = owner
        .get("/api/v1/sites/alpha/timeseries?period=today&metric=visitors,pageviews,bounce_rate&granularity=hour")
        .await
        .expect(200);
    assert_eq!(ts.body["series"]["granularity"], "hour");
    let points = ts.body["series"]["points"].as_array().unwrap();
    assert_eq!(points.len(), 24);
    let total: f64 = points
        .iter()
        .filter_map(|p| p["values"]["pageviews"].as_f64())
        .sum();
    assert_eq!(total, 4.0);
    assert!(points[0]["previous"].is_object(), "aligned comparison");
    let ts = owner
        .get("/api/v1/sites/alpha/timeseries?period=30d")
        .await
        .expect(200);
    assert_eq!(ts.body["series"]["granularity"], "day");
    assert_eq!(
        ts.body["series"]["metrics"],
        json!(["visitors", "pageviews"])
    );
    assert_eq!(ts.body["series"]["points"].as_array().unwrap().len(), 30);
    owner
        .get("/api/v1/sites/alpha/timeseries?metric=happiness")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/timeseries?granularity=fortnight")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/timeseries?period=30d&granularity=minute")
        .await
        .problem(400);

    // Breakdowns: every dimension answers.
    for d in pagemeter::stats::filter::Dimension::ALL {
        let r = owner
            .get(&format!(
                "/api/v1/sites/alpha/breakdown/{}?period=today",
                d.as_str()
            ))
            .await;
        assert_eq!(r.status, 200, "{}: {}", d.as_str(), r.body);
        assert_eq!(r.body["breakdown"]["dimension"], d.as_str());
    }
    let pages = owner
        .get("/api/v1/sites/alpha/breakdown/page?period=today&limit=2")
        .await
        .expect(200);
    let b = &pages.body["breakdown"];
    assert_eq!(b["total"], 4);
    assert_eq!(b["items"].as_array().unwrap().len(), 2);
    let page2 = owner
        .get("/api/v1/sites/alpha/breakdown/page?period=today&limit=2&offset=2")
        .await
        .expect(200);
    assert_eq!(
        page2.body["breakdown"]["items"].as_array().unwrap().len(),
        2
    );
    let all: Vec<String> = b["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page2.body["breakdown"]["items"].as_array().unwrap())
        .map(|i| i["value"].as_str().unwrap().to_string())
        .collect();
    let mut sorted = all.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 4, "pages don't repeat across pages: {all:?}");
    let search = owner
        .get("/api/v1/sites/alpha/breakdown/page?period=today&search=DOCS")
        .await
        .expect(200);
    assert_eq!(search.body["breakdown"]["total"], 2);
    owner
        .get("/api/v1/sites/alpha/breakdown/page?period=today&sort=pageviews")
        .await
        .expect(200);
    owner
        .get("/api/v1/sites/alpha/breakdown/page?sort=alphabet")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/breakdown/page?limit=0")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/breakdown/page?limit=lots")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/breakdown/colour")
        .await
        .problem(400);
    let ch = owner
        .get("/api/v1/sites/alpha/breakdown/channel?period=today")
        .await
        .expect(200);
    let values: Vec<&str> = ch.body["breakdown"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["value"].as_str().unwrap())
        .collect();
    assert!(
        values.contains(&"search") && values.contains(&"email"),
        "{values:?}"
    );
    let ev = owner
        .get("/api/v1/sites/alpha/breakdown/event?period=today")
        .await
        .expect(200);
    assert_eq!(ev.body["breakdown"]["items"][0]["value"], "signup");

    // Trending and realtime.
    let tr = owner
        .get("/api/v1/sites/alpha/trending?period=today&dimension=page&limit=5")
        .await
        .expect(200);
    assert!(tr.body["trending"]["newcomers"].is_array());
    owner
        .get("/api/v1/sites/alpha/trending?period=today&compare=none")
        .await
        .problem(400);
    owner
        .get("/api/v1/sites/alpha/trending?dimension=colour")
        .await
        .problem(400);
    let rt = owner.get("/api/v1/sites/alpha/realtime").await.expect(200);
    assert_eq!(rt.body["realtime"]["live_visitors"], 4);
    assert_eq!(
        rt.body["realtime"]["pageviews_per_minute"]
            .as_array()
            .unwrap()
            .len(),
        30
    );
    assert_eq!(rt.body["realtime"]["feed"].as_array().unwrap().len(), 5);
    let rt = owner
        .get("/api/v1/sites/alpha/realtime?feed=0")
        .await
        .expect(200);
    assert!(rt.body["realtime"].get("feed").is_none());

    // The site now reports its data dates.
    let site = owner.get("/api/v1/sites/alpha").await.expect(200);
    assert_eq!(site.body["first_data"], today);
    assert_eq!(site.body["last_data"], today);
    srv.stop().await;
}

/// §9.4: a public dashboard hides referrer URLs unless the owner enables
/// them, including from filters written with spaces around the dimension
/// (which the filter parser accepts), so they can't be probed by count.
#[tokio::test]
async fn public_dashboards_hide_referrer_urls() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .create_site("alpha", "alpha.example")
        .await
        .expect(201);
    let r = owner
        .patch("/api/v1/sites/alpha", json!({"public": true}))
        .await
        .expect(200);
    let slug = r.body["settings"]["public_slug"]
        .as_str()
        .unwrap()
        .to_string();
    send_hit(
        &srv,
        "203.0.113.10",
        json!({"s": "alpha", "k": "pv", "u": "https://alpha.example/", "r": "https://intranet.example/secret-plan"}),
    )
    .await;
    srv.flush();

    let path = |q: &str| format!("/api/v1/share/{slug}/summary?period=today&filter={q}");
    srv.anon(reqwest::Method::GET, &path("country:is_not:XX"))
        .await
        .expect(200);
    for f in [
        "referrer:contains:secret",
        "%20referrer:contains:secret",
        "referrer%20:contains:secret",
        "%09referrer:is:https://intranet.example/secret-plan",
    ] {
        srv.anon(reqwest::Method::GET, &path(f)).await.problem(404);
    }
    for p in [
        format!("/api/v1/share/{slug}/breakdown/referrer?period=today"),
        format!("/api/v1/share/{slug}/trending?period=today&dimension=referrer"),
        format!("/api/v1/share/{slug}/breakdown/page?period=today&filter=%20referrer:contains:s"),
    ] {
        srv.anon(reqwest::Method::GET, &p).await.problem(404);
    }

    // Enabled by the owner, the filter works.
    owner
        .patch("/api/v1/sites/alpha", json!({"public_referrers": true}))
        .await
        .expect(200);
    let r = srv
        .anon(reqwest::Method::GET, &path("%20referrer:contains:secret"))
        .await
        .expect(200);
    assert_eq!(r.body["summary"]["visitors"]["value"], 1.0, "{}", r.body);
    srv.stop().await;
}

#[tokio::test]
async fn goals_and_conversion_rates() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .create_site("alpha", "alpha.example")
        .await
        .expect(201);
    // Four visits from four IPs: two from the newsletter. Visit 1 signs up
    // twice and views /thanks twice; visit 3 views only /thanks-preview.
    let pv = |path: &str, r: &str| json!({"s": "alpha", "k": "pv", "u": format!("https://alpha.example{path}"), "r": r});
    let signup = json!({"s": "alpha", "k": "ev", "n": "signup", "u": "https://alpha.example/"});
    send_hit(&srv, "203.0.113.1", pv("/?utm_source=newsletter", "")).await;
    send_hit(&srv, "203.0.113.1", signup.clone()).await;
    send_hit(&srv, "203.0.113.1", signup.clone()).await;
    send_hit(&srv, "203.0.113.1", pv("/thanks", "")).await;
    // Not a reload: another page came in between.
    send_hit(&srv, "203.0.113.1", pv("/", "")).await;
    send_hit(&srv, "203.0.113.1", pv("/thanks", "")).await;
    send_hit(&srv, "203.0.113.2", pv("/?utm_source=newsletter", "")).await;
    send_hit(
        &srv,
        "203.0.113.3",
        pv("/thanks-preview", "https://www.google.com/"),
    )
    .await;
    send_hit(&srv, "203.0.113.4", pv("/", "")).await;
    send_hit(&srv, "203.0.113.4", signup.clone()).await;
    srv.flush();

    // No goals yet: the site lists none, results are empty.
    let site = owner.get("/api/v1/sites/alpha").await.expect(200);
    assert_eq!(site.body["goals"], json!([]));
    let r = owner
        .get("/api/v1/sites/alpha/goals?period=today")
        .await
        .expect(200);
    assert_eq!(r.body["goals"], json!([]));

    let g = owner
        .post(
            "/api/v1/sites/alpha/goals",
            json!({"label": "Newsletter signup", "kind": "event", "value": " signup "}),
        )
        .await
        .expect(201);
    assert_eq!(g.body["value"], "signup");
    let signup_id = g.body["id"].as_i64().unwrap();
    // A page goal is stored normalised, like recorded paths; no label → the path.
    let g = owner
        .post(
            "/api/v1/sites/alpha/goals",
            json!({"kind": "page", "value": "/thanks/"}),
        )
        .await
        .expect(201);
    assert_eq!(g.body["value"], "/thanks");
    assert_eq!(g.body["label"], "/thanks");
    // Validation and duplicates.
    for body in [
        json!({"kind": "page", "value": "thanks"}),
        json!({"kind": "page", "value": "/docs/*"}),
        json!({"kind": "event", "value": "  "}),
        json!({"kind": "event", "value": "x", "label": "y".repeat(101)}),
    ] {
        owner
            .post("/api/v1/sites/alpha/goals", body)
            .await
            .problem(422);
    }
    owner
        .post(
            "/api/v1/sites/alpha/goals",
            json!({"kind": "bogus", "value": "x"}),
        )
        .await
        .problem(400);
    owner
        .post(
            "/api/v1/sites/alpha/goals",
            json!({"kind": "event", "value": "signup"}),
        )
        .await
        .problem(409);

    let site = owner.get("/api/v1/sites/alpha").await.expect(200);
    assert_eq!(site.body["goals"].as_array().unwrap().len(), 2);

    // 4 visits; signup: visits 1 and 4 (visit 1's two events count once);
    // /thanks: visit 1 only (twice, counted once; /thanks-preview isn't it).
    let r = owner
        .get("/api/v1/sites/alpha/goals?period=today")
        .await
        .expect(200);
    let goals = r.body["goals"].as_array().unwrap();
    assert_eq!(goals.len(), 2, "{}", r.body);
    assert_eq!(goals[0]["label"], "Newsletter signup");
    assert_eq!(goals[0]["kind"], "event");
    assert_eq!(
        (
            goals[0]["conversions"].as_i64(),
            goals[0]["visits"].as_i64()
        ),
        (Some(2), Some(4)),
        "{}",
        r.body
    );
    assert_eq!(goals[0]["rate"], 0.5);
    assert_eq!(
        (
            goals[1]["conversions"].as_i64(),
            goals[1]["visits"].as_i64()
        ),
        (Some(1), Some(4))
    );
    assert_eq!(r.body["approximate"], false);
    let summary = owner
        .get("/api/v1/sites/alpha/summary?period=today")
        .await
        .expect(200);
    assert_eq!(summary.body["summary"]["visits"]["value"], 4.0);

    // Filters apply: newsletter visits 2, one signed up.
    let r = owner
        .get("/api/v1/sites/alpha/goals?period=today&filter=utm_source:is:newsletter")
        .await
        .expect(200);
    assert_eq!(r.body["goals"][0]["conversions"], 1);
    assert_eq!(r.body["goals"][0]["visits"], 2);
    assert_eq!(r.body["filters"], json!(["utm_source:is:newsletter"]));
    // No visits: rate null.
    let r = owner
        .get("/api/v1/sites/alpha/goals?period=today&filter=country:is:ZZ")
        .await
        .expect(200);
    assert_eq!(r.body["goals"][0]["visits"], 0);
    assert_eq!(r.body["goals"][0]["rate"], Value::Null);

    // A read token sees results but can't change goals.
    let t = owner
        .token("reader", &["read"], &["alpha"], false)
        .await
        .expect(201);
    let secret = t.body["token"].as_str().unwrap().to_string();
    srv.bearer(
        &secret,
        reqwest::Method::GET,
        "/api/v1/sites/alpha/goals?period=today",
        None,
    )
    .await
    .expect(200);
    srv.bearer(
        &secret,
        reqwest::Method::POST,
        "/api/v1/sites/alpha/goals",
        Some(json!({"kind": "event", "value": "x"})),
    )
    .await
    .problem(403);
    srv.bearer(
        &secret,
        reqwest::Method::DELETE,
        &format!("/api/v1/sites/alpha/goals/{signup_id}"),
        None,
    )
    .await
    .problem(403);

    // Public dashboards don't have goal results.
    let r = owner
        .patch("/api/v1/sites/alpha", json!({"public": true}))
        .await
        .expect(200);
    let slug = r.body["settings"]["public_slug"]
        .as_str()
        .unwrap()
        .to_string();
    srv.anon(reqwest::Method::GET, &format!("/api/v1/share/{slug}/goals"))
        .await
        .problem(404);
    srv.anon(reqwest::Method::GET, "/api/v1/sites/alpha/goals")
        .await
        .problem(401);

    // Removing a goal removes only its definition.
    owner
        .delete(&format!("/api/v1/sites/alpha/goals/{signup_id}"))
        .await
        .expect(204);
    owner
        .delete(&format!("/api/v1/sites/alpha/goals/{signup_id}"))
        .await
        .problem(404);
    owner
        .delete("/api/v1/sites/alpha/goals/abc")
        .await
        .problem(404);
    let r = owner
        .get("/api/v1/sites/alpha/goals?period=today")
        .await
        .expect(200);
    assert_eq!(r.body["goals"].as_array().unwrap().len(), 1);
    let s = owner
        .get("/api/v1/sites/alpha/summary?period=today")
        .await
        .expect(200);
    assert_eq!(s.body["summary"]["events"]["value"], 3.0);
    srv.stop().await;
}

// ---------------------------------------------------------------------------
// 10. Server-side counting

#[tokio::test]
async fn server_side_counting() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .create_site("alpha", "alpha.example")
        .await
        .expect(201);
    owner.create_site("beta", "beta.example").await.expect(201);
    let count = owner
        .token("backend", &["count"], &["alpha"], false)
        .await
        .expect(201);
    let count_secret = count.body["token"].as_str().unwrap().to_string();
    let read = owner
        .token("reader", &["read"], &[], true)
        .await
        .expect(201);
    let read_secret = read.body["token"].as_str().unwrap().to_string();
    let post = reqwest::Method::POST;

    let ev = |extra: Value| {
        let mut e = json!({"site": "alpha", "kind": "pageview", "url": "https://alpha.example/api-page",
                           "user_agent": CHROME, "ip": "198.51.100.90"});
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };

    // A read token can't count.
    let r = srv
        .bearer(
            &read_secret,
            post.clone(),
            "/api/v1/events",
            Some(json!({"events": [ev(json!({}))]})),
        )
        .await
        .expect(200);
    assert_eq!(r.body["accepted"], 0);
    assert_eq!(r.body["errors"][0]["index"], 0);
    // Nor can a signed-in user (counting is for backends).
    let r = owner
        .post("/api/v1/events", json!({"events": [ev(json!({}))]}))
        .await
        .expect(200);
    assert_eq!(r.body["accepted"], 0);
    srv.anon(post.clone(), "/api/v1/events").await.problem(401);

    // At most 500 events.
    let many: Vec<Value> = (0..501).map(|_| ev(json!({}))).collect();
    srv.bearer(
        &count_secret,
        post.clone(),
        "/api/v1/events",
        Some(json!({"events": many})),
    )
    .await
    .problem(400);
    srv.bearer(
        &count_secret,
        post.clone(),
        "/api/v1/events",
        Some(json!({"nope": 1})),
    )
    .await
    .problem(400);

    let yesterday_ts = now() - 30 * 3600;
    let ts = |t: i64| jiff::Timestamp::from_second(t).unwrap().to_string();
    let events = json!({"events": [
        ev(json!({})),                                                     // 0 ok
        ev(json!({"site": "nope"})),                                       // 1 unknown site
        ev(json!({"site": "beta", "url": "https://beta.example/"})),       // 2 not covered by the token
        ev(json!({"kind": "click"})),                                      // 3 bad kind
        ev(json!({"timestamp": ts(now() - 49 * 3600)})),                   // 4 too old
        ev(json!({"timestamp": ts(now() + 3600)})),                        // 5 future
        ev(json!({"timestamp": "yesterday"})),                             // 6 not RFC 3339
        ev(json!({"ip": "999.1.1.1"})),                                    // 7 bad IP
        ev(json!({"kind": "event", "name": "purchase"})),                  // 8 ok
        ev(json!({"kind": "event"})),                                      // 9 event without name
        ev(json!({"user_agent": null, "ip": "198.51.100.91"})),            // 10 ok without UA
        ev(json!({"url": "https://evil.example/"})),                       // 11 foreign domain
        ev(json!({"timestamp": ts(yesterday_ts), "ip": "198.51.100.92", "url": "/backdated"})), // 12 ok
        ev(json!({"user_agent": "curl/8.0"})),                             // 13 bot UA
    ]});
    let r = srv
        .bearer(&count_secret, post.clone(), "/api/v1/events", Some(events))
        .await
        .expect(200);
    assert_eq!(r.body["accepted"], 4, "{}", r.body);
    let failed: Vec<i64> = r.body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["index"].as_i64().unwrap())
        .collect();
    assert_eq!(failed, vec![1, 2, 3, 4, 5, 6, 7, 9, 11, 13], "{}", r.body);
    assert!(
        r.body["errors"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["error"].as_str().is_some_and(|s| !s.is_empty()))
    );
    srv.flush();

    let today = owner
        .get("/api/v1/sites/alpha/summary?period=today")
        .await
        .expect(200);
    assert_eq!(
        today.body["summary"]["pageviews"]["value"], 2.0,
        "{}",
        today.body
    );
    assert_eq!(today.body["summary"]["events"]["value"], 1.0);
    let day = jiff::Timestamp::from_second(yesterday_ts)
        .unwrap()
        .in_tz("UTC")
        .unwrap()
        .date();
    let back = owner
        .get(&format!(
            "/api/v1/sites/alpha/summary?start={day}&end={day}&compare=none"
        ))
        .await
        .expect(200);
    assert_eq!(
        back.body["summary"]["pageviews"]["value"], 1.0,
        "backdated event on its own day: {}",
        back.body
    );
    let pages = owner
        .get(&format!(
            "/api/v1/sites/alpha/breakdown/page?start={day}&end={day}"
        ))
        .await
        .expect(200);
    assert_eq!(pages.body["breakdown"]["items"][0]["value"], "/backdated");
    srv.stop().await;
}

// ---------------------------------------------------------------------------
// 11. OpenAPI, 12. headers

#[tokio::test]
async fn openapi_matches_the_routes() {
    let srv = Srv::start().await;
    let doc = srv
        .anon(reqwest::Method::GET, "/api/v1/openapi.json")
        .await
        .expect(200);
    assert!(doc.header("content-type").starts_with("application/json"));
    let spec = doc.body;
    assert!(
        spec["openapi"].as_str().unwrap().starts_with("3.1"),
        "{}",
        spec["openapi"]
    );
    assert_eq!(spec["info"]["title"], "Pagemeter API");
    assert!(spec["components"]["securitySchemes"]["bearer"].is_object());

    // The served document equals the generated one.
    let generated = serde_json::to_value(pagemeter::api::openapi()).unwrap();
    assert_eq!(spec["paths"], generated["paths"]);

    let paths = spec["paths"].as_object().unwrap();
    assert!(paths.len() >= 30, "{} paths", paths.len());
    let mut operations = 0;
    for (path, item) in paths {
        assert!(path.starts_with("/api/v1/"), "{path}");
        let concrete = path
            .split('/')
            .map(|seg| if seg.starts_with('{') { "1" } else { seg })
            .collect::<Vec<_>>()
            .join("/");
        for method in ["get", "post", "patch", "delete", "put"] {
            let Some(op) = item.get(method) else { continue };
            operations += 1;
            assert!(
                op["responses"].is_object(),
                "{method} {path} documents responses"
            );
            assert!(op["tags"].is_array(), "{method} {path} has a tag");
            let m = reqwest::Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
            let mut req = srv.client.request(m, format!("{}{concrete}", srv.base));
            if method != "get" && method != "delete" {
                req = req
                    .header("content-type", "application/json")
                    .body((json!({})).to_string());
            }
            let r = to_resp(req.send().await.unwrap()).await;
            assert_ne!(r.status, 405, "{method} {path} is routed");
            assert!(
                !(r.status == 404 && r.body["detail"] == "endpoint not found"),
                "{method} {path} is routed: {}",
                r.body
            );
        }
    }
    assert!(operations >= 40, "{operations} operations");

    // Undocumented API paths don't exist.
    for (m, p) in [
        (reqwest::Method::GET, "/api/v1/nope"),
        (reqwest::Method::POST, "/api/v1/sites/alpha/purge"),
        (reqwest::Method::GET, "/api/v1/"),
    ] {
        let r = srv.anon(m, p).await;
        assert_eq!(
            r.header("content-type"),
            "application/problem+json",
            "{p}: {} {}",
            r.status,
            r.body
        );
        let r = r.problem(404);
        assert_eq!(r.body["detail"], "endpoint not found", "{p}");
    }
    let r = srv.anon(reqwest::Method::PUT, "/api/v1/sites").await;
    assert_eq!(r.status, 405);
    srv.stop().await;
}

#[tokio::test]
async fn security_headers_everywhere() {
    let srv = Srv::start().await;
    for path in [
        "/api/v1/auth/status",
        "/api/v1/sites",
        "/api/v1/nope",
        "/healthz",
        "/api/v1/openapi.json",
    ] {
        let r = srv.anon(reqwest::Method::GET, path).await;
        let csp = r.header("content-security-policy");
        assert!(csp.contains("default-src 'self'"), "{path}: {csp}");
        assert!(csp.contains("frame-ancestors 'none'"), "{path}: {csp}");
        assert_eq!(r.header("x-content-type-options"), "nosniff", "{path}");
        assert_eq!(r.header("referrer-policy"), "same-origin", "{path}");
        assert!(r.header("set-cookie").is_empty(), "{path} sets no cookie");
    }
    // Problem responses for errors that come from axum itself.
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/login", srv.base))
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    to_resp(r).await.problem(400);
    srv.stop().await;
}

/// An admin token limited to some sites manages only tokens limited to
/// those sites, not its creator's other tokens.
#[tokio::test]
async fn site_limited_admin_tokens_manage_only_their_sites_tokens() {
    let srv = Srv::start().await;
    let mut owner = srv.owner().await;
    owner
        .create_site("alpha", "alpha.example")
        .await
        .expect(201);
    owner.create_site("beta", "beta.example").await.expect(201);
    let mk = |name: &str, body: Value| {
        let mut b = body;
        b["name"] = json!(name);
        b
    };
    let alpha_admin = owner
        .post(
            "/api/v1/tokens",
            mk(
                "alpha-admin",
                json!({"scopes": ["admin", "read"], "sites": ["alpha"]}),
            ),
        )
        .await
        .expect(201);
    let secret = alpha_admin.body["token"].as_str().unwrap().to_string();
    let beta = owner
        .post(
            "/api/v1/tokens",
            mk("beta-read", json!({"scopes": ["read"], "sites": ["beta"]})),
        )
        .await
        .expect(201);
    let all = owner
        .post(
            "/api/v1/tokens",
            mk("all-read", json!({"scopes": ["read"], "all_sites": true})),
        )
        .await
        .expect(201);
    let alpha_read = owner
        .post(
            "/api/v1/tokens",
            mk(
                "alpha-read",
                json!({"scopes": ["read"], "sites": ["alpha"]}),
            ),
        )
        .await
        .expect(201);

    let list = srv
        .bearer(&secret, reqwest::Method::GET, "/api/v1/tokens", None)
        .await
        .expect(200);
    let mut names: Vec<&str> = list
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["alpha-admin", "alpha-read"]);
    for other in [&beta, &all] {
        let id = other.body["id"].as_i64().unwrap();
        srv.bearer(
            &secret,
            reqwest::Method::DELETE,
            &format!("/api/v1/tokens/{id}"),
            None,
        )
        .await
        .problem(404);
    }
    let id = alpha_read.body["id"].as_i64().unwrap();
    srv.bearer(
        &secret,
        reqwest::Method::DELETE,
        &format!("/api/v1/tokens/{id}"),
        None,
    )
    .await
    .expect(204);
    // The owner still sees the others.
    let list = owner.get("/api/v1/tokens").await.expect(200);
    assert_eq!(list.body.as_array().unwrap().len(), 3);
}

/// Sign-in attempts with an impossibly long email address are refused
/// without becoming rate-limit state.
#[tokio::test]
async fn oversized_sign_in_attempts_are_refused() {
    let srv = Srv::start().await;
    let _owner = srv.owner().await;
    let mut b = srv.browser("198.51.100.30");
    let long = format!("{}@example.com", "a".repeat(300_000));
    let r = b.login(&long, "wrong password!!").await.problem(401);
    let normal = b
        .login("nobody@example.com", "wrong password!!")
        .await
        .problem(401);
    assert_eq!(r.body, normal.body, "the same answer as any wrong sign-in");
    b.login("owner@example.com", &"x".repeat(5_000))
        .await
        .problem(401);
    b.login("owner@example.com", PASSWORD).await.expect(200);
}
