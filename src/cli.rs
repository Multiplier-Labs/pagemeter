// SPDX-License-Identifier: MIT OR Apache-2.0

//! The command line (SPEC §11.3). Every flag has a `PAGEMETER_*`
//! environment-variable equivalent.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::config::{ServeConfig, normalize_base_path};
use crate::sites::{self, SiteChanges};

#[derive(Debug, Parser)]
#[command(
    name = "pagemeter",
    version,
    about = "Self-hosted, privacy-friendly web analytics"
)]
pub struct Cli {
    /// The database file.
    #[arg(
        long,
        global = true,
        env = "PAGEMETER_DB",
        default_value = "./pagemeter.db"
    )]
    pub db: PathBuf,

    /// Log format.
    #[arg(
        long,
        global = true,
        env = "PAGEMETER_LOG_FORMAT",
        default_value = "logfmt"
    )]
    pub log_format: LogFormat,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum LogFormat {
    Logfmt,
    Json,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the server.
    Serve(ServeArgs),
    /// Manage sites.
    #[command(subcommand)]
    Site(SiteCommand),
    /// Manage users.
    #[command(subcommand)]
    User(UserCommand),
    /// Manage API tokens.
    #[command(subcommand)]
    Token(TokenCommand),
    /// Export a site's page views and events (CSV or NDJSON).
    Export {
        #[arg(long)]
        site: String,
        /// First day (YYYY-MM-DD, site time zone).
        #[arg(long)]
        start: Option<String>,
        /// Last day, inclusive.
        #[arg(long)]
        end: Option<String>,
        #[arg(long, default_value = "ndjson")]
        format: String,
        /// Output file (default: standard output).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Import Pagemeter NDJSON (an export, raw history, or users).
    Import {
        #[arg(long)]
        site: String,
        file: PathBuf,
        /// The instance's URL, to print full password links for imported
        /// users.
        #[arg(long, env = "PAGEMETER_URL")]
        url: Option<String>,
        /// Allow user lines that create owners.
        #[arg(long)]
        allow_owner: bool,
    },
    /// Copy the database to FILE with SQLite's online backup API.
    Backup {
        /// Destination; must not exist.
        file: PathBuf,
    },
    /// Measure ingestion throughput and latency on synthetic data.
    Bench(crate::bench::BenchArgs),
    /// Run the MCP server over stdio, reading the database read-only.
    Mcp,
    /// Print the version.
    Version,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Address to listen on.
    #[arg(long, env = "PAGEMETER_LISTEN", default_value = "127.0.0.1:8080")]
    pub listen: SocketAddr,
    /// Serve everything under this path prefix, e.g. /stats.
    #[arg(long, env = "PAGEMETER_BASE_PATH", default_value = "")]
    pub base_path: String,
    /// A MaxMind GeoLite2 or DB-IP Lite .mmdb file for country and region.
    #[arg(long, env = "PAGEMETER_GEOIP")]
    pub geoip: Option<PathBuf>,
    /// Trust X-Forwarded-For (or --client-ip-header) and CDN country headers.
    #[arg(long, env = "PAGEMETER_TRUST_PROXY")]
    pub trust_proxy: bool,
    /// Header with the client IP, instead of the last X-Forwarded-For entry.
    #[arg(long, env = "PAGEMETER_CLIENT_IP_HEADER", requires = "trust_proxy")]
    pub client_ip_header: Option<String>,
    /// Don't mark cookies Secure (plain-HTTP local development only).
    #[arg(long, env = "PAGEMETER_INSECURE_COOKIES")]
    pub insecure_cookies: bool,
    /// Expose Prometheus metrics on this address.
    #[arg(long, env = "PAGEMETER_METRICS_LISTEN")]
    pub metrics_listen: Option<SocketAddr>,
    /// The instance's public URL, e.g. https://stats.example.com (for links
    /// in emails).
    #[arg(long, env = "PAGEMETER_URL")]
    pub public_url: Option<String>,
    /// SMTP server for invitation emails: smtps://user:pass@host:465 or
    /// smtp://user:pass@host:587?tls=required.
    #[arg(long, env = "PAGEMETER_SMTP_URL", hide_env_values = true, requires_all = ["smtp_from", "public_url"])]
    pub smtp_url: Option<String>,
    /// Sender of invitation emails, e.g. "Pagemeter <stats@example.com>".
    #[arg(long, env = "PAGEMETER_SMTP_FROM")]
    pub smtp_from: Option<String>,
    /// Capacity of the in-memory ingestion queue.
    #[arg(long, env = "PAGEMETER_QUEUE_SIZE", default_value_t = crate::ingest::DEFAULT_QUEUE_SIZE)]
    pub queue_size: usize,
}

#[derive(Debug, Subcommand)]
pub enum SiteCommand {
    /// Add a site.
    Add {
        /// Short code used in the tracking snippet ([a-z0-9-], 2–40).
        code: String,
        /// Domain(s) the site is served on (repeatable).
        #[arg(long = "domain", required = true)]
        domains: Vec<String>,
        /// Display name (defaults to the code).
        #[arg(long)]
        name: Option<String>,
        /// IANA time zone, e.g. Europe/Tallinn.
        #[arg(long, default_value = "UTC")]
        timezone: String,
        #[command(flatten)]
        settings: SiteSettings,
    },
    /// List sites.
    List {
        /// Output JSON.
        #[arg(long)]
        json: bool,
    },
    /// Change a site's settings.
    Edit {
        code: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        timezone: Option<String>,
        /// Add a domain (repeatable).
        #[arg(long = "add-domain")]
        add_domains: Vec<String>,
        /// Remove a domain (repeatable).
        #[arg(long = "remove-domain")]
        remove_domains: Vec<String>,
        /// Stop an ignored IP or range being ignored (repeatable).
        #[arg(long = "unignore-ip")]
        remove_ignored_ips: Vec<String>,
        #[arg(long)]
        enabled: Option<bool>,
        #[command(flatten)]
        settings: SiteSettings,
    },
    /// Delete a site and all its data.
    Delete {
        code: String,
        /// Confirm deletion.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum UserCommand {
    /// Add a user. The password comes from PAGEMETER_PASSWORD or a prompt;
    /// with --no-password a one-time link is printed instead.
    Add {
        email: String,
        /// owner, admin or viewer.
        #[arg(long, default_value = "viewer")]
        role: String,
        #[arg(long, default_value = "")]
        name: String,
        /// Site the user can access (admins and viewers; repeatable).
        #[arg(long = "site")]
        sites: Vec<String>,
        #[arg(long)]
        no_password: bool,
        /// The instance's URL, to print full links.
        #[arg(long, env = "PAGEMETER_URL")]
        url: Option<String>,
    },
    /// Create a one-time invitation link (valid 72 hours).
    Invite {
        email: String,
        #[arg(long, default_value = "viewer")]
        role: String,
        #[arg(long = "site")]
        sites: Vec<String>,
        #[arg(long, env = "PAGEMETER_URL")]
        url: Option<String>,
    },
    /// List users.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Set a user's password (ends their sessions), or print a link with
    /// --link.
    Password {
        email: String,
        #[arg(long)]
        link: bool,
        #[arg(long, env = "PAGEMETER_URL")]
        url: Option<String>,
    },
    /// Turn off a user's two-factor authentication.
    #[command(name = "reset-2fa")]
    Reset2fa { email: String },
    /// Delete a user.
    Delete {
        email: String,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// Create an instance API token; it's printed once.
    Create {
        #[arg(long)]
        name: String,
        /// read, count or admin (repeatable).
        #[arg(long = "scope", required = true)]
        scopes: Vec<String>,
        /// Restrict to a site (repeatable); or use --all-sites.
        #[arg(long = "site")]
        sites: Vec<String>,
        #[arg(long)]
        all_sites: bool,
        /// Expire after this many days.
        #[arg(long)]
        expires_days: Option<u32>,
    },
    /// List tokens (never their secrets).
    List {
        #[arg(long)]
        json: bool,
    },
    /// Revoke a token by its prefix (e.g. pm_k3x9q2ab) or id.
    Revoke { token: String },
}

#[derive(Debug, Args)]
pub struct SiteSettings {
    /// Count subdomains of the site's domains as the site.
    #[arg(long)]
    pub subdomains: Option<bool>,
    /// Accept hits from localhost and private addresses.
    #[arg(long)]
    pub allow_local: Option<bool>,
    /// Drop hits from visitors who send Global Privacy Control.
    #[arg(long)]
    pub honour_gpc: Option<bool>,
    /// Strip all query parameters from page URLs.
    #[arg(long)]
    pub strip_all_query: Option<bool>,
    /// Extra query parameters to strip (comma-separated; replaces the list).
    #[arg(long, value_delimiter = ',')]
    pub strip_params: Option<Vec<String>>,
    /// Path globs never to track (comma-separated; replaces the list).
    #[arg(long, value_delimiter = ',')]
    pub exclude_paths: Option<Vec<String>>,
    /// Ignore hits from an IP or CIDR range (repeatable).
    #[arg(long = "ignore-ip")]
    pub ignore_ips: Vec<String>,
    /// Keep data for 6, 12, 24 or 36 months, or "forever".
    #[arg(long)]
    pub retention: Option<Retention>,
}

#[derive(Debug, Clone, Copy)]
pub struct Retention(Option<u32>);

impl std::str::FromStr for Retention {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "forever" {
            return Ok(Retention(None));
        }
        let m: u32 = s
            .trim_end_matches("mo")
            .parse()
            .map_err(|_| "expected 6, 12, 24, 36 or forever".to_string())?;
        Ok(Retention(Some(m)))
    }
}

impl SiteSettings {
    fn apply(self, c: &mut SiteChanges) {
        c.include_subdomains = self.subdomains;
        c.allow_local = self.allow_local;
        c.honour_gpc = self.honour_gpc;
        c.strip_all_query = self.strip_all_query;
        c.strip_params = self.strip_params.map(clean_list);
        c.excluded_paths = self.exclude_paths.map(clean_list);
        c.add_ignored_ips = self.ignore_ips;
        c.retention_months = self.retention.map(|r| r.0);
    }
}

fn clean_list(v: Vec<String>) -> Vec<String> {
    v.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Set up logging. `stderr_only` keeps stdout clean for protocols that use
/// it (`pagemeter mcp`).
fn init_logging(format: LogFormat, stderr_only: bool) {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let filter = EnvFilter::try_from_env("PAGEMETER_LOG")
        .unwrap_or_else(|_| EnvFilter::new("info,rmcp=warn"));
    let registry = tracing_subscriber::registry().with(filter);
    match format {
        LogFormat::Logfmt if stderr_only => registry
            .with(
                tracing_logfmt::builder()
                    .layer()
                    .with_writer(std::io::stderr),
            )
            .init(),
        LogFormat::Logfmt => registry.with(tracing_logfmt::layer()).init(),
        LogFormat::Json => registry
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_writer(std::io::stderr),
            )
            .init(),
    }
}

pub fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(cli.log_format, matches!(cli.command, Command::Mcp));
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), crate::server::BoxError> {
    match cli.command {
        Command::Mcp => {
            use rmcp::ServiceExt;
            let db = cli.db.clone();
            if !db.exists() {
                return Err(format!("no database at {}", db.display()).into());
            }
            // Check the schema up front, with a clear error.
            crate::db::open_read_only(&db)?;
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(async move {
                    let service = crate::mcp::PagemeterMcp::stdio(db)
                        .serve(rmcp::transport::stdio())
                        .await?;
                    service.waiting().await?;
                    Ok::<(), crate::server::BoxError>(())
                })
        }
        Command::Version => {
            println!("pagemeter {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Serve(a) => {
            let cfg = ServeConfig {
                db: cli.db,
                listen: a.listen,
                base_path: normalize_base_path(&a.base_path)?,
                geoip: a.geoip,
                trust_proxy: a.trust_proxy,
                client_ip_header: a.client_ip_header,
                insecure_cookies: a.insecure_cookies,
                metrics_listen: a.metrics_listen,
                queue_size: a.queue_size.max(1),
                threads: None,
                public_url: a.public_url,
                smtp_url: a.smtp_url,
                smtp_from: a.smtp_from,
            };
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(crate::server::run(cfg))
        }
        Command::Backup { file } => {
            let conn = crate::db::open(&cli.db)?;
            crate::db::backup(&conn, &file)?;
            println!("backed up {} to {}", cli.db.display(), file.display());
            Ok(())
        }
        Command::Bench(args) => crate::bench::run(args),
        Command::Import {
            site,
            file,
            url,
            allow_owner,
        } => {
            let conn = crate::db::open(&cli.db)?;
            let site =
                crate::sites::find(&conn, &site)?.ok_or_else(|| format!("no site {site:?}"))?;
            let r = crate::import::import(
                &conn,
                &site,
                &file,
                &crate::import::Options { allow_owner },
                |n| eprint!("\rimported {n} rows"),
            )?;
            eprintln!();
            if r.already_imported {
                println!(
                    "{} was already imported into {}; nothing to do",
                    file.display(),
                    site.code
                );
                return Ok(());
            }
            if r.resumed_after > 0 {
                println!("resumed after line {}", r.resumed_after);
            }
            println!("imported {} rows into {}", r.rows, site.code);
            for (day, (pv, ev)) in &r.per_day {
                println!("{day}\t{pv} page views\t{ev} events");
            }
            for (email, token) in &r.users {
                println!(
                    "user {email}: set a password at {}",
                    link(url.as_deref(), token)
                );
            }
            for email in &r.users_existing {
                println!("user {email} already exists; left unchanged");
            }
            Ok(())
        }
        Command::Export {
            site,
            start,
            end,
            format,
            output,
        } => {
            let conn = crate::db::open(&cli.db)?;
            let site =
                crate::sites::find(&conn, &site)?.ok_or_else(|| format!("no site {site:?}"))?;
            let tz = jiff::tz::TimeZone::get(&site.timezone)?;
            let bound =
                |d: Option<String>, next: bool| -> Result<Option<i64>, crate::server::BoxError> {
                    let Some(d) = d else { return Ok(None) };
                    let d: jiff::civil::Date = d.parse()?;
                    let d = if next { d.tomorrow()? } else { d };
                    Ok(Some(crate::stats::period::local_midnight(d, &tz)?))
                };
            let (start, end) = (bound(start, false)?, bound(end, true)?);
            let format: crate::export::Format = format.parse()?;
            let n = match output {
                Some(path) => {
                    let mut f = std::io::BufWriter::new(std::fs::File::create(&path)?);
                    crate::export::export(&conn, &site, start, end, format, &mut f)?
                }
                None => {
                    let stdout = std::io::stdout();
                    let mut lock = std::io::BufWriter::new(stdout.lock());
                    crate::export::export(&conn, &site, start, end, format, &mut lock)?
                }
            };
            eprintln!("exported {n} rows");
            Ok(())
        }
        Command::Site(cmd) => site_command(&cli.db, cmd),
        Command::User(cmd) => user_command(&cli.db, cmd),
        Command::Token(cmd) => token_command(&cli.db, cmd),
    }
}

fn site_command(db: &std::path::Path, cmd: SiteCommand) -> Result<(), crate::server::BoxError> {
    let conn = crate::db::open(db)?;
    match cmd {
        SiteCommand::Add {
            code,
            domains,
            name,
            timezone,
            settings,
        } => {
            let mut c = SiteChanges {
                name,
                timezone: Some(timezone),
                add_domains: domains,
                ..Default::default()
            };
            settings.apply(&mut c);
            sites::create(&conn, &code, &c)?;
            println!("added site {code}");
            println!(
                "snippet: <script defer data-site=\"{code}\" src=\"https://YOUR-PAGEMETER-HOST/p.js\"></script>"
            );
        }
        SiteCommand::List { json } => {
            let list = sites::load_all(&conn)?;
            if json {
                let v: Vec<_> = list
                    .iter()
                    .map(|s| {
                        serde_json::json!({
                            "code": s.code, "name": s.name, "timezone": s.timezone,
                            "enabled": s.enabled, "domains": s.domains,
                            "include_subdomains": s.include_subdomains,
                            "allow_local": s.allow_local, "honour_gpc": s.honour_gpc,
                            "strip_all_query": s.query.strip_all,
                            "strip_params": s.query.extra_strip,
                            "excluded_paths": s.excluded_paths,
                            "ignored_ips": s.ignored_ips.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
                            "retention_months": s.retention_months,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                for s in list {
                    println!(
                        "{}\t{}\t{}\t{}{}",
                        s.code,
                        s.name,
                        s.timezone,
                        s.domains.join(","),
                        if s.enabled { "" } else { "\t(disabled)" }
                    );
                }
            }
        }
        SiteCommand::Edit {
            code,
            name,
            timezone,
            add_domains,
            remove_domains,
            remove_ignored_ips,
            enabled,
            settings,
        } => {
            let mut c = SiteChanges {
                name,
                timezone,
                enabled,
                add_domains,
                remove_domains,
                remove_ignored_ips,
                ..Default::default()
            };
            settings.apply(&mut c);
            sites::update(&conn, &code, &c)?;
            println!("updated site {code}");
        }
        SiteCommand::Delete { code, yes } => {
            if !yes {
                return Err("deleting a site removes all its data; pass --yes to confirm".into());
            }
            sites::delete(&conn, &code)?;
            println!("deleted site {code}");
        }
    }
    Ok(())
}

/// Read a password from PAGEMETER_PASSWORD, or prompt twice.
fn read_password() -> Result<String, crate::server::BoxError> {
    if let Ok(p) = std::env::var("PAGEMETER_PASSWORD")
        && !p.is_empty()
    {
        return Ok(p);
    }
    let a = rpassword::prompt_password("Password: ")?;
    let b = rpassword::prompt_password("Repeat: ")?;
    if a != b {
        return Err("the passwords don't match".into());
    }
    Ok(a)
}

/// A one-time link as the server serves it: under `PAGEMETER_BASE_PATH`,
/// if set (the URL may also include the base path itself).
fn link(url: Option<&str>, token: &str) -> String {
    let base = std::env::var("PAGEMETER_BASE_PATH")
        .ok()
        .and_then(|b| normalize_base_path(&b).ok())
        .unwrap_or_default();
    let path = crate::api::users::link_path(&base, token);
    match url {
        Some(u) => crate::api::users::link_url(u, &path),
        None => format!("<your Pagemeter URL>{path}"),
    }
}

fn user_by_email(
    conn: &rusqlite::Connection,
    email: &str,
) -> Result<crate::accounts::User, crate::server::BoxError> {
    crate::accounts::find_user(conn, email)?.ok_or_else(|| format!("no user {email:?}").into())
}

fn user_command(db: &std::path::Path, cmd: UserCommand) -> Result<(), crate::server::BoxError> {
    use crate::accounts::{self, Role};
    let conn = crate::db::open(db)?;
    let now = accounts::now();
    match cmd {
        UserCommand::Add {
            email,
            role,
            name,
            sites,
            no_password,
            url,
        } => {
            let role: Role = role.parse()?;
            let password = if no_password {
                None
            } else {
                Some(read_password()?)
            };
            let id =
                accounts::create_user(&conn, &email, &name, role, password.as_deref(), &sites)?;
            // The instance is claimed once it has a user.
            accounts::ensure_setup_token(&conn, db)?;
            println!("added {} {email}", role.as_str());
            if no_password {
                let t = accounts::create_password_link(&conn, id, None, now)?;
                println!(
                    "password link (valid 72 hours): {}",
                    link(url.as_deref(), &t)
                );
            }
        }
        UserCommand::Invite {
            email,
            role,
            sites,
            url,
        } => {
            let role: Role = role.parse()?;
            let t = accounts::create_invite(&conn, &email, role, &sites, None, now)?;
            println!(
                "invitation link (valid 72 hours): {}",
                link(url.as_deref(), &t)
            );
        }
        UserCommand::List { json } => {
            let users = accounts::list_users(&conn)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&users)?);
            } else {
                for u in users {
                    println!(
                        "{}\t{}\t{}\t{}{}",
                        u.email,
                        u.role.as_str(),
                        if u.role == Role::Owner {
                            "all sites".into()
                        } else {
                            u.sites.join(",")
                        },
                        if u.totp_enabled { "2fa" } else { "-" },
                        if u.has_password {
                            ""
                        } else {
                            "\t(no password yet)"
                        }
                    );
                }
            }
        }
        UserCommand::Password {
            email,
            link: as_link,
            url,
        } => {
            let u = user_by_email(&conn, &email)?;
            if as_link {
                let t = accounts::create_password_link(&conn, u.id, None, now)?;
                println!(
                    "password link (valid 72 hours): {}",
                    link(url.as_deref(), &t)
                );
            } else {
                accounts::set_password(&conn, u.id, &read_password()?, None)?;
                println!("password changed; {email}'s sessions have ended");
            }
        }
        UserCommand::Reset2fa { email } => {
            let u = user_by_email(&conn, &email)?;
            accounts::totp_disable(&conn, u.id)?;
            println!("two-factor authentication is off for {email}");
        }
        UserCommand::Delete { email, yes } => {
            if !yes {
                return Err("pass --yes to delete the user".into());
            }
            let u = user_by_email(&conn, &email)?;
            accounts::delete_user(&conn, u.id)?;
            println!("deleted {email}");
        }
    }
    Ok(())
}

fn token_command(db: &std::path::Path, cmd: TokenCommand) -> Result<(), crate::server::BoxError> {
    use crate::accounts;
    let conn = crate::db::open(db)?;
    let now = accounts::now();
    match cmd {
        TokenCommand::Create {
            name,
            scopes,
            sites,
            all_sites,
            expires_days,
        } => {
            let bits = accounts::parse_scopes(&scopes)?;
            let expires = expires_days.map(|d| now + i64::from(d) * 86_400);
            let (secret, t) =
                accounts::create_token(&conn, &name, bits, all_sites, &sites, None, expires, now)?;
            println!("{secret}");
            eprintln!(
                "created token pm_{} ({}) for {}; it isn't shown again",
                t.prefix,
                t.scopes.join(", "),
                if t.all_sites {
                    "all sites".into()
                } else {
                    t.sites.join(", ")
                }
            );
        }
        TokenCommand::List { json } => {
            let mut tokens = accounts::list_tokens(&conn, None)?;
            for u in accounts::list_users(&conn)? {
                tokens.extend(accounts::list_tokens(&conn, Some(u.id))?);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&tokens)?);
            } else {
                for t in tokens {
                    println!(
                        "pm_{}\t{}\t{}\t{}\tlast used {}",
                        t.prefix,
                        t.name,
                        t.scopes.join(","),
                        if t.all_sites {
                            "all sites".into()
                        } else {
                            t.sites.join(",")
                        },
                        t.last_used_at
                            .and_then(|s| jiff::Timestamp::from_second(s).ok())
                            .map_or("never".into(), |s| s.strftime("%Y-%m-%d %H:%M").to_string())
                    );
                }
            }
        }
        TokenCommand::Revoke { token } => {
            let t = match token.parse::<i64>() {
                Ok(id) => accounts::get_token(&conn, id)?,
                Err(_) => accounts::find_token_by_prefix(&conn, &token)?,
            };
            accounts::revoke_token(&conn, t.id)?;
            println!("revoked pm_{}", t.prefix);
        }
    }
    Ok(())
}
