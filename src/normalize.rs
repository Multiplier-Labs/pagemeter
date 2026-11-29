// SPDX-License-Identifier: MIT OR Apache-2.0

//! URL, path and referrer normalisation (SPEC §5.1, §5.2).

/// How the query string of a page URL is treated for one site.
#[derive(Debug, Clone, Default)]
pub struct QueryPolicy {
    /// Drop the whole query string ("strip all query parameters").
    pub strip_all: bool,
    /// Site-specific parameter names to strip, in addition to the built-in list.
    pub extra_strip: Vec<String>,
}

/// Campaign tags parsed from `utm_*` parameters of the landing URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Campaign {
    pub source: Option<String>,
    pub medium: Option<String>,
    pub campaign: Option<String>,
    pub content: Option<String>,
    pub term: Option<String>,
}

impl Campaign {
    pub fn is_empty(&self) -> bool {
        self.source.is_none()
            && self.medium.is_none()
            && self.campaign.is_none()
            && self.content.is_none()
            && self.term.is_none()
    }
}

/// A page URL after normalisation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageUrl {
    /// Lower-cased host without port; empty when the input was a bare path.
    pub host: String,
    /// Normalised pathname only (no query), e.g. `/docs/install`.
    pub pathname: String,
    /// What is stored: pathname plus `?` and the normalised query, if any.
    pub path: String,
    pub campaign: Campaign,
}

/// A referrer reduced to scheme, host and path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Referrer {
    /// `scheme://host/path` with no query or fragment (for `android-app://`
    /// referrers, `android-app://<package>`).
    pub url: String,
    /// Lower-cased host (for `android-app://` referrers, the package name).
    pub host: String,
    /// True for `android-app://` referrers.
    pub android_app: bool,
}

/// Normalise a page URL (absolute `http(s)` URL, or a path starting with `/`).
/// Returns `None` when the input can't be parsed or uses another scheme.
pub fn normalize_page_url(_input: &str, _policy: &QueryPolicy) -> Option<PageUrl> {
    todo!("implemented in the normalisation work package")
}

/// Normalise a referrer. Returns `None` for empty or unparseable values.
pub fn normalize_referrer(_input: &str) -> Option<Referrer> {
    todo!("implemented in the normalisation work package")
}

/// Trim an event name and cap it at 100 characters. `None` if empty.
pub fn normalize_event_name(_input: &str) -> Option<String> {
    todo!("implemented in the normalisation work package")
}
