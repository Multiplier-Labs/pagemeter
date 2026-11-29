// SPDX-License-Identifier: MIT OR Apache-2.0

//! Source classification (SPEC §5.3), driven by `data/sources.toml`.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::normalize::{Campaign, Referrer};

/// The channel of a visit. The discriminants are stored in the database and
/// must never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Channel {
    Direct = 0,
    Website = 1,
    Search = 2,
    Social = 3,
    Email = 4,
    Ai = 5,
    Campaign = 6,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Direct => "direct",
            Channel::Website => "website",
            Channel::Search => "search",
            Channel::Social => "social",
            Channel::Email => "email",
            Channel::Ai => "ai",
            Channel::Campaign => "campaign",
        }
    }

    pub fn from_code(code: u8) -> Option<Channel> {
        Some(match code {
            0 => Channel::Direct,
            1 => Channel::Website,
            2 => Channel::Search,
            3 => Channel::Social,
            4 => Channel::Email,
            5 => Channel::Ai,
            6 => Channel::Campaign,
            _ => return None,
        })
    }
}

/// The classification result for a visit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub channel: Channel,
    /// Display name: engine/network/assistant/provider name, `utm_source`,
    /// referrer host without `www.`, or `Direct`.
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcesFile {
    source: Vec<SourceEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceEntry {
    name: String,
    channel: String,
    hosts: Vec<String>,
    #[serde(default)]
    apps: Vec<String>,
}

/// A named source with its channel.
#[derive(Debug)]
struct Known {
    name: String,
    channel: Channel,
}

/// Host-to-name classifier built from `data/sources.toml`.
#[derive(Debug)]
pub struct Classifier {
    known: Vec<Known>,
    /// Exact domain (matches it and its subdomains) → index into `known`.
    domains: HashMap<String, usize>,
    /// Wildcard prefix (`google` for `google.*`) → index into `known`.
    wildcards: HashMap<String, usize>,
    /// Android package name → index into `known`.
    apps: HashMap<String, usize>,
}

/// Second-level labels commonly used under country-code TLDs
/// (`co.uk`, `com.au`, `ne.jp`, …), for `name.*` patterns.
fn is_generic_sld(label: &str) -> bool {
    label.len() <= 3
        && label.bytes().all(|b| b.is_ascii_lowercase())
        && matches!(
            label,
            "co" | "com"
                | "net"
                | "org"
                | "ac"
                | "gov"
                | "edu"
                | "or"
                | "ne"
                | "gob"
                | "go"
                | "nic"
                | "web"
        )
}

/// A label that can be a top-level domain.
fn is_tld(label: &str) -> bool {
    !label.is_empty()
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && label.bytes().any(|b| b.is_ascii_lowercase())
}

/// The lengths (in bytes, including the leading dot) of public-suffix-like
/// tails of `suffix` that a `name.*` pattern may stand for: `.com`, `.de`,
/// `.co.uk`, `.com.au`.
fn wildcard_tails(suffix: &str) -> impl Iterator<Item = usize> + '_ {
    let mut labels = suffix.rsplit('.');
    let last = labels.next().unwrap_or("");
    let second = labels.next();
    let one = is_tld(last).then_some(last.len() + 1);
    let two = (is_tld(last) && last.len() == 2)
        .then_some(())
        .and(second)
        .filter(|s| is_generic_sld(s))
        .map(|s| s.len() + last.len() + 2);
    one.into_iter().chain(two)
}

impl Classifier {
    /// The classifier for the built-in `data/sources.toml`.
    pub fn builtin() -> &'static Classifier {
        static CLASSIFIER: OnceLock<Classifier> = OnceLock::new();
        CLASSIFIER.get_or_init(|| {
            Classifier::from_toml(include_str!("../data/sources.toml"))
                .unwrap_or_else(|e| panic!("data/sources.toml is invalid: {e}"))
        })
    }

    /// Build a classifier from a `sources.toml` document.
    pub fn from_toml(text: &str) -> Result<Classifier, String> {
        let file: SourcesFile = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut classifier = Classifier {
            known: Vec::new(),
            domains: HashMap::new(),
            wildcards: HashMap::new(),
            apps: HashMap::new(),
        };
        for entry in file.source {
            let channel = match entry.channel.as_str() {
                "search" => Channel::Search,
                "ai" => Channel::Ai,
                "social" => Channel::Social,
                "email" => Channel::Email,
                other => return Err(format!("{}: unknown channel {other:?}", entry.name)),
            };
            if entry.name.trim().is_empty() {
                return Err("a source has an empty name".into());
            }
            if entry.hosts.is_empty() && entry.apps.is_empty() {
                return Err(format!("{}: no hosts or apps", entry.name));
            }
            let index = classifier.known.len();
            for pattern in &entry.hosts {
                let pattern = pattern.trim().to_ascii_lowercase();
                let valid = !pattern.is_empty()
                    && !pattern.starts_with('.')
                    && pattern
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'*'));
                if !valid {
                    return Err(format!("{}: invalid host pattern {pattern:?}", entry.name));
                }
                let (map, key) = match pattern.strip_suffix(".*") {
                    Some(prefix) if !prefix.contains('*') && !prefix.is_empty() => {
                        (&mut classifier.wildcards, prefix.to_owned())
                    }
                    _ if pattern.contains('*') => {
                        return Err(format!(
                            "{}: `*` is only allowed as `name.*`: {pattern:?}",
                            entry.name
                        ));
                    }
                    _ => (&mut classifier.domains, pattern.clone()),
                };
                if map.insert(key, index).is_some() {
                    return Err(format!("duplicate host pattern {pattern:?}"));
                }
            }
            for app in &entry.apps {
                let app = app.trim().to_ascii_lowercase();
                if app.is_empty() {
                    return Err(format!("{}: empty app package", entry.name));
                }
                if classifier.apps.insert(app.clone(), index).is_some() {
                    return Err(format!("duplicate app package {app:?}"));
                }
            }
            classifier.known.push(Known {
                name: entry.name,
                channel,
            });
        }
        Ok(classifier)
    }

    /// Look up a referrer host. The longest matching suffix of the host wins;
    /// at equal length an exact domain beats a `name.*` pattern.
    fn lookup_host(&self, host: &str) -> Option<&Known> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let mut suffix = host.as_str();
        loop {
            if let Some(&i) = self.domains.get(suffix) {
                return Some(&self.known[i]);
            }
            for tail in wildcard_tails(suffix) {
                let prefix = &suffix[..suffix.len().saturating_sub(tail)];
                if prefix.is_empty() {
                    continue;
                }
                if let Some(&i) = self.wildcards.get(prefix) {
                    return Some(&self.known[i]);
                }
            }
            suffix = suffix.split_once('.')?.1;
        }
    }

    fn lookup(&self, referrer: &Referrer) -> Option<&Known> {
        if referrer.android_app {
            self.apps.get(&referrer.host).map(|&i| &self.known[i])
        } else {
            self.lookup_host(&referrer.host)
        }
    }

    /// The name a referrer is shown under, without considering campaigns.
    fn referrer_source(&self, referrer: &Referrer) -> Source {
        if let Some(known) = self.lookup(referrer) {
            return Source {
                channel: known.channel,
                name: known.name.clone(),
            };
        }
        let name = if referrer.android_app {
            referrer.host.clone()
        } else {
            referrer
                .host
                .strip_prefix("www.")
                .filter(|rest| !rest.is_empty())
                .unwrap_or(&referrer.host)
                .to_owned()
        };
        Source {
            channel: Channel::Website,
            name,
        }
    }

    /// Classify a visit from its landing campaign and (external) referrer.
    /// The caller passes `None` for internal or absent referrers.
    ///
    /// Rules, first match wins (SPEC §5.3). One deliberate deviation from the
    /// order of the table: `utm_medium=email` (or `e-mail`) is checked
    /// *before* the Campaign rule, because Campaign matches any `utm_medium`
    /// and the Email row's `utm_medium=email` clause could otherwise never
    /// apply.
    pub fn classify(&self, referrer: Option<&Referrer>, campaign: &Campaign) -> Source {
        let from_referrer = referrer.map(|r| self.referrer_source(r));

        let medium_is_email = campaign
            .medium
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("email") || m.eq_ignore_ascii_case("e-mail"));
        if medium_is_email {
            let name = campaign
                .source
                .clone()
                .or_else(|| {
                    from_referrer
                        .as_ref()
                        .filter(|s| s.channel == Channel::Email)
                        .map(|s| s.name.clone())
                })
                .unwrap_or_else(|| "Email".to_owned());
            return Source {
                channel: Channel::Email,
                name,
            };
        }

        if campaign.source.is_some() || campaign.medium.is_some() {
            let name = campaign
                .source
                .clone()
                .or_else(|| from_referrer.as_ref().map(|s| s.name.clone()))
                .unwrap_or_else(|| "(not set)".to_owned());
            return Source {
                channel: Channel::Campaign,
                name,
            };
        }

        from_referrer.unwrap_or_else(|| Source {
            channel: Channel::Direct,
            name: "Direct".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::normalize_referrer;

    fn classify_ref(referrer: &str) -> (Channel, String) {
        let r = normalize_referrer(referrer).expect(referrer);
        let s = Classifier::builtin().classify(Some(&r), &Campaign::default());
        (s.channel, s.name)
    }

    fn known(host: &str) -> Option<(Channel, &'static str)> {
        Classifier::builtin()
            .lookup_host(host)
            .map(|k| (k.channel, k.name.as_str()))
    }

    fn campaign(source: Option<&str>, medium: Option<&str>) -> Campaign {
        Campaign {
            source: source.map(str::to_owned),
            medium: medium.map(str::to_owned),
            ..Campaign::default()
        }
    }

    #[test]
    fn builtin_data_file_is_valid() {
        let c = Classifier::from_toml(include_str!("../data/sources.toml")).unwrap();
        assert!(c.known.len() > 50);
    }

    #[test]
    fn channel_codes_round_trip() {
        for code in 0..=6u8 {
            let channel = Channel::from_code(code).unwrap();
            assert_eq!(channel as u8, code);
            assert!(!channel.as_str().is_empty());
        }
        assert_eq!(Channel::from_code(7), None);
    }

    #[test]
    fn rejects_invalid_files() {
        for bad in [
            "[[source]]\nname='A'\nchannel='nope'\nhosts=['a.com']",
            "[[source]]\nname='A'\nchannel='search'\nhosts=['a.com']\n[[source]]\nname='B'\nchannel='search'\nhosts=['a.com']",
            "[[source]]\nname='A'\nchannel='search'\nhosts=['*.a.com']",
            "[[source]]\nname='A'\nchannel='search'\nhosts=[]",
            "[[source]]\nname='A'\nchannel='search'\nhosts=['a b.com']",
            "[[source]]\nname='A'\nchannel='search'\nhosts=['a.com']\nextra=1",
            "not toml [",
        ] {
            assert!(Classifier::from_toml(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn search_engines() {
        assert_eq!(known("www.google.com"), Some((Channel::Search, "Google")));
        assert_eq!(known("google.com"), Some((Channel::Search, "Google")));
        assert_eq!(known("www.bing.com"), Some((Channel::Search, "Bing")));
        assert_eq!(
            known("duckduckgo.com"),
            Some((Channel::Search, "DuckDuckGo"))
        );
        assert_eq!(known("search.yahoo.com"), Some((Channel::Search, "Yahoo")));
        assert_eq!(known("yandex.ru"), Some((Channel::Search, "Yandex")));
        assert_eq!(known("www.baidu.com"), Some((Channel::Search, "Baidu")));
        assert_eq!(known("www.ecosia.org"), Some((Channel::Search, "Ecosia")));
        assert_eq!(
            known("search.brave.com"),
            Some((Channel::Search, "Brave Search"))
        );
        assert_eq!(known("brave.com"), None);
        assert_eq!(
            known("www.startpage.com"),
            Some((Channel::Search, "Startpage"))
        );
        assert_eq!(known("www.qwant.com"), Some((Channel::Search, "Qwant")));
        assert_eq!(known("search.naver.com"), Some((Channel::Search, "Naver")));
        assert_eq!(known("search.seznam.cz"), Some((Channel::Search, "Seznam")));
        assert_eq!(known("kagi.com"), Some((Channel::Search, "Kagi")));
    }

    #[test]
    fn wildcard_matches_country_domains() {
        for host in [
            "google.de",
            "www.google.de",
            "www.google.co.uk",
            "google.com.au",
            "www.google.co.jp",
            "www.google.com.br",
            "images.google.fr",
        ] {
            assert_eq!(known(host), Some((Channel::Search, "Google")), "{host}");
        }
        assert_eq!(
            known("de.search.yahoo.com"),
            Some((Channel::Search, "Yahoo"))
        );
        assert_eq!(known("yandex.com.tr"), Some((Channel::Search, "Yandex")));
        assert_eq!(
            known("www.pinterest.co.uk"),
            Some((Channel::Social, "Pinterest"))
        );
    }

    #[test]
    fn false_positive_guards() {
        assert_eq!(known("notgoogle.com"), None);
        assert_eq!(known("google.example.github.io"), None);
        assert_eq!(known("google.com.evil.net"), None);
        assert_eq!(known("xgithub.com"), None);
        assert_eq!(known("github.com.evil.net"), None);
        assert_eq!(known("mygoogle.co.uk"), None);
        assert_eq!(known("google.github.io"), None);
        assert_eq!(known("tco.example"), None);
        assert_eq!(known("example.com"), None);
        assert_eq!(known(""), None);
    }

    #[test]
    fn most_specific_match_wins() {
        assert_eq!(known("mail.google.com"), Some((Channel::Email, "Gmail")));
        assert_eq!(known("gemini.google.com"), Some((Channel::Ai, "Gemini")));
        assert_eq!(known("bard.google.com"), Some((Channel::Ai, "Gemini")));
        assert_eq!(
            known("news.ycombinator.com"),
            Some((Channel::Social, "Hacker News"))
        );
        assert_eq!(known("ycombinator.com"), None);
        assert_eq!(
            known("mail.yahoo.com"),
            Some((Channel::Email, "Yahoo Mail"))
        );
        assert_eq!(
            known("mail.yahoo.co.jp"),
            Some((Channel::Email, "Yahoo Mail"))
        );
        assert_eq!(
            known("search.yahoo.co.jp"),
            Some((Channel::Search, "Yahoo Japan"))
        );
        assert_eq!(
            known("mail.yandex.ru"),
            Some((Channel::Email, "Yandex Mail"))
        );
        assert_eq!(
            known("email.seznam.cz"),
            Some((Channel::Email, "Seznam Email"))
        );
    }

    #[test]
    fn ai_assistants() {
        assert_eq!(known("chatgpt.com"), Some((Channel::Ai, "ChatGPT")));
        assert_eq!(known("chat.openai.com"), Some((Channel::Ai, "ChatGPT")));
        assert_eq!(known("openai.com"), None);
        assert_eq!(known("claude.ai"), Some((Channel::Ai, "Claude")));
        assert_eq!(
            known("www.perplexity.ai"),
            Some((Channel::Ai, "Perplexity"))
        );
        assert_eq!(
            known("copilot.microsoft.com"),
            Some((Channel::Ai, "Copilot"))
        );
        assert_eq!(known("chat.mistral.ai"), Some((Channel::Ai, "Le Chat")));
        assert_eq!(known("chat.deepseek.com"), Some((Channel::Ai, "DeepSeek")));
        assert_eq!(known("grok.com"), Some((Channel::Ai, "Grok")));
        assert_eq!(known("www.meta.ai"), Some((Channel::Ai, "Meta AI")));
    }

    #[test]
    fn social_networks() {
        assert_eq!(known("t.co"), Some((Channel::Social, "X")));
        assert_eq!(known("twitter.com"), Some((Channel::Social, "X")));
        assert_eq!(known("mobile.twitter.com"), Some((Channel::Social, "X")));
        assert_eq!(known("x.com"), Some((Channel::Social, "X")));
        assert_eq!(known("l.facebook.com"), Some((Channel::Social, "Facebook")));
        assert_eq!(
            known("lm.facebook.com"),
            Some((Channel::Social, "Facebook"))
        );
        assert_eq!(known("m.facebook.com"), Some((Channel::Social, "Facebook")));
        assert_eq!(known("lnkd.in"), Some((Channel::Social, "LinkedIn")));
        assert_eq!(
            known("www.linkedin.com"),
            Some((Channel::Social, "LinkedIn"))
        );
        assert_eq!(known("old.reddit.com"), Some((Channel::Social, "Reddit")));
        assert_eq!(known("out.reddit.com"), Some((Channel::Social, "Reddit")));
        assert_eq!(known("m.youtube.com"), Some((Channel::Social, "YouTube")));
        assert_eq!(
            known("mastodon.social"),
            Some((Channel::Social, "Mastodon"))
        );
        assert_eq!(known("bsky.app"), Some((Channel::Social, "Bluesky")));
        assert_eq!(known("lobste.rs"), Some((Channel::Social, "Lobsters")));
        assert_eq!(known("github.com"), Some((Channel::Social, "GitHub")));
        assert_eq!(known("gist.github.com"), Some((Channel::Social, "GitHub")));
        assert_eq!(
            known("stackoverflow.com"),
            Some((Channel::Social, "Stack Overflow"))
        );
        assert_eq!(
            known("unix.stackexchange.com"),
            Some((Channel::Social, "Stack Exchange"))
        );
    }

    #[test]
    fn webmail() {
        assert_eq!(known("outlook.live.com"), Some((Channel::Email, "Outlook")));
        assert_eq!(
            known("outlook.office.com"),
            Some((Channel::Email, "Outlook"))
        );
        assert_eq!(
            known("mail.proton.me"),
            Some((Channel::Email, "Proton Mail"))
        );
        assert_eq!(
            known("app.fastmail.com"),
            Some((Channel::Email, "Fastmail"))
        );
        assert_eq!(
            known("www.icloud.com"),
            Some((Channel::Email, "iCloud Mail"))
        );
        assert_eq!(known("www.gmx.net"), Some((Channel::Email, "GMX")));
        assert_eq!(known("mail.zoho.eu"), Some((Channel::Email, "Zoho Mail")));
        assert_eq!(known("app.tuta.com"), Some((Channel::Email, "Tuta")));
    }

    #[test]
    fn host_lookup_is_case_insensitive() {
        assert_eq!(known("WWW.Google.COM"), Some((Channel::Search, "Google")));
        assert_eq!(known("www.google.com."), Some((Channel::Search, "Google")));
    }

    #[test]
    fn android_apps() {
        assert_eq!(
            classify_ref("android-app://com.google.android.gm"),
            (Channel::Email, "Gmail".into())
        );
        assert_eq!(
            classify_ref(
                "android-app://com.google.android.googlequicksearchbox/https/www.google.com"
            ),
            (Channel::Search, "Google".into())
        );
        assert_eq!(
            classify_ref("android-app://com.slack"),
            (Channel::Social, "Slack".into())
        );
        assert_eq!(
            classify_ref("android-app://com.linkedin.android"),
            (Channel::Social, "LinkedIn".into())
        );
        assert_eq!(
            classify_ref("android-app://com.reddit.frontpage"),
            (Channel::Social, "Reddit".into())
        );
        assert_eq!(
            classify_ref("android-app://com.twitter.android"),
            (Channel::Social, "X".into())
        );
        assert_eq!(
            classify_ref("android-app://org.telegram.messenger"),
            (Channel::Social, "Telegram".into())
        );
        assert_eq!(
            classify_ref("android-app://com.microsoft.office.outlook"),
            (Channel::Email, "Outlook".into())
        );
        assert_eq!(
            classify_ref("android-app://com.example.reader"),
            (Channel::Website, "com.example.reader".into())
        );
    }

    #[test]
    fn unknown_referrers_are_websites() {
        assert_eq!(
            classify_ref("https://www.example.org/blog/post"),
            (Channel::Website, "example.org".into())
        );
        assert_eq!(
            classify_ref("https://blog.example.org/"),
            (Channel::Website, "blog.example.org".into())
        );
    }

    #[test]
    fn direct() {
        let s = Classifier::builtin().classify(None, &Campaign::default());
        assert_eq!(
            s,
            Source {
                channel: Channel::Direct,
                name: "Direct".into()
            }
        );
    }

    #[test]
    fn campaign_beats_referrer() {
        let r = normalize_referrer("https://www.google.com/").unwrap();
        let s =
            Classifier::builtin().classify(Some(&r), &campaign(Some("newsletter"), Some("cpc")));
        assert_eq!(
            s,
            Source {
                channel: Channel::Campaign,
                name: "newsletter".into()
            }
        );
    }

    #[test]
    fn campaign_with_medium_only() {
        let r = normalize_referrer("https://www.google.com/").unwrap();
        let s = Classifier::builtin().classify(Some(&r), &campaign(None, Some("cpc")));
        assert_eq!(
            s,
            Source {
                channel: Channel::Campaign,
                name: "Google".into()
            }
        );

        let r = normalize_referrer("https://www.example.org/").unwrap();
        let s = Classifier::builtin().classify(Some(&r), &campaign(None, Some("cpc")));
        assert_eq!(
            s,
            Source {
                channel: Channel::Campaign,
                name: "example.org".into()
            }
        );

        let s = Classifier::builtin().classify(None, &campaign(None, Some("cpc")));
        assert_eq!(
            s,
            Source {
                channel: Channel::Campaign,
                name: "(not set)".into()
            }
        );
    }

    #[test]
    fn campaign_without_referrer() {
        let s = Classifier::builtin().classify(None, &campaign(Some("hn"), None));
        assert_eq!(
            s,
            Source {
                channel: Channel::Campaign,
                name: "hn".into()
            }
        );
    }

    #[test]
    fn utm_medium_email_is_email() {
        let c = Classifier::builtin();
        let s = c.classify(None, &campaign(Some("weekly"), Some("Email")));
        assert_eq!(
            s,
            Source {
                channel: Channel::Email,
                name: "weekly".into()
            }
        );

        let s = c.classify(None, &campaign(Some("weekly"), Some("e-mail")));
        assert_eq!(s.channel, Channel::Email);

        let gmail = normalize_referrer("https://mail.google.com/").unwrap();
        let s = c.classify(Some(&gmail), &campaign(None, Some("email")));
        assert_eq!(
            s,
            Source {
                channel: Channel::Email,
                name: "Gmail".into()
            }
        );

        let other = normalize_referrer("https://www.example.org/").unwrap();
        let s = c.classify(Some(&other), &campaign(None, Some("email")));
        assert_eq!(
            s,
            Source {
                channel: Channel::Email,
                name: "Email".into()
            }
        );

        let s = c.classify(None, &campaign(None, Some("email")));
        assert_eq!(
            s,
            Source {
                channel: Channel::Email,
                name: "Email".into()
            }
        );

        // Not an exact match: a regular campaign.
        let s = c.classify(None, &campaign(Some("x"), Some("email-footer")));
        assert_eq!(s.channel, Channel::Campaign);
    }

    #[test]
    fn webmail_referrer_without_campaign_is_email() {
        assert_eq!(
            classify_ref("https://mail.google.com/mail/u/0/"),
            (Channel::Email, "Gmail".into())
        );
    }

    #[test]
    fn non_campaign_utm_fields_alone_are_not_a_campaign() {
        let c = Campaign {
            campaign: Some("spring".into()),
            ..Campaign::default()
        };
        let s = Classifier::builtin().classify(None, &c);
        assert_eq!(s.channel, Channel::Direct);
    }
}
