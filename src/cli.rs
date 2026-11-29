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
    /// Copy the database to FILE with SQLite's online backup API.
    Backup {
        /// Destination; must not exist.
        file: PathBuf,
    },
    /// Measure ingestion throughput and latency on synthetic data.
    Bench(crate::bench::BenchArgs),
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

fn init_logging(format: LogFormat) {
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let filter =
        EnvFilter::try_from_env("PAGEMETER_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter);
    match format {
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
    init_logging(cli.log_format);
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
        Command::Site(cmd) => site_command(&cli.db, cmd),
    }
}

fn site_command(db: &std::path::Path, cmd: SiteCommand) -> Result<(), crate::server::BoxError> {
    let mut conn = crate::db::open(db)?;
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
            sites::create(&mut conn, &code, &c)?;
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
            sites::update(&mut conn, &code, &c)?;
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
