// SPDX-License-Identifier: MIT OR Apache-2.0

//! Source classification (SPEC §5.3), driven by `data/sources.toml`.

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

/// Host-to-name classifier built from `data/sources.toml`.
#[derive(Debug)]
pub struct Classifier {}

impl Classifier {
    /// The classifier for the built-in `data/sources.toml`.
    pub fn builtin() -> &'static Classifier {
        todo!("implemented in the classification work package")
    }

    /// Classify a visit from its landing campaign and (external) referrer.
    /// The caller passes `None` for internal or absent referrers.
    pub fn classify(&self, _referrer: Option<&Referrer>, _campaign: &Campaign) -> Source {
        todo!("implemented in the classification work package")
    }
}
