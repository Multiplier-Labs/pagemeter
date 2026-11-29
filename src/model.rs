// SPDX-License-Identifier: MIT OR Apache-2.0

//! Types shared between the ingestion stages.

use crate::classify::Source;
use crate::normalize::Campaign;
use crate::ua::UaInfo;

/// Page view or event. The discriminants are stored in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Pageview = 0,
    Event = 1,
}

/// Device class from the viewport width (§5.4). Stored in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Device {
    Unknown = 0,
    Phone = 1,
    Tablet = 2,
    Laptop = 3,
    Desktop = 4,
}

impl Device {
    pub fn from_width(width: Option<u32>) -> Device {
        match width {
            None | Some(0) => Device::Unknown,
            Some(w) if w < 640 => Device::Phone,
            Some(w) if w < 1024 => Device::Tablet,
            Some(w) if w < 1440 => Device::Laptop,
            Some(_) => Device::Desktop,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Device::Unknown => "unknown",
            Device::Phone => "phone",
            Device::Tablet => "tablet",
            Device::Laptop => "laptop",
            Device::Desktop => "desktop",
        }
    }
}

/// The stored width bucket: rounded down to a multiple of 50 px, capped at
/// 10,000 px, so the exact viewport isn't kept.
pub fn width_bucket(width: Option<u32>) -> Option<u32> {
    match width {
        None | Some(0) => None,
        Some(w) => Some(w.min(10_000) / 50 * 50),
    }
}

/// Why a hit was dropped (§4.7, §12.3). Each has its own metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DropReason {
    Bot,
    Prefetch,
    RateLimit,
    IgnoredIp,
    /// From a loopback or private address on a site that doesn't allow it.
    LocalAddress,
    ExcludedPath,
    UnknownSite,
    RejectedDomain,
    /// The visitor sent Global Privacy Control and the site honours it.
    Gpc,
    /// Missing or unusable URL or event name.
    Invalid,
    /// A reload of the same page by the same visitor within 10 s.
    Reload,
    QueueFull,
    /// The batch couldn't be written to the database.
    WriteError,
}

impl DropReason {
    pub const ALL: [DropReason; 13] = [
        DropReason::Bot,
        DropReason::Prefetch,
        DropReason::RateLimit,
        DropReason::IgnoredIp,
        DropReason::LocalAddress,
        DropReason::ExcludedPath,
        DropReason::UnknownSite,
        DropReason::RejectedDomain,
        DropReason::Gpc,
        DropReason::Invalid,
        DropReason::Reload,
        DropReason::QueueFull,
        DropReason::WriteError,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DropReason::Bot => "bot",
            DropReason::Prefetch => "prefetch",
            DropReason::RateLimit => "rate_limit",
            DropReason::IgnoredIp => "ignored_ip",
            DropReason::LocalAddress => "local_address",
            DropReason::ExcludedPath => "excluded_path",
            DropReason::UnknownSite => "unknown_site",
            DropReason::RejectedDomain => "rejected_domain",
            DropReason::Gpc => "gpc",
            DropReason::Invalid => "invalid",
            DropReason::Reload => "reload",
            DropReason::QueueFull => "queue_full",
            DropReason::WriteError => "write_error",
        }
    }

    pub fn index(self) -> usize {
        DropReason::ALL.iter().position(|r| *r == self).unwrap()
    }
}

/// A hit that passed filtering and was normalised and classified, on its way
/// to the writer. Holds no IP address and no user agent.
#[derive(Debug, Clone)]
pub struct PendingHit {
    pub site_id: i64,
    /// Unix seconds, UTC.
    pub ts: i64,
    /// The salt epoch (UTC day number) the visitor ID belongs to.
    pub epoch: i64,
    /// Daily-rotating, non-reversible visitor ID. Kept only in memory.
    pub visitor: [u8; 16],
    pub kind: Kind,
    pub path: String,
    pub title: Option<String>,
    pub event: Option<String>,
    /// The source this hit would give a new visit.
    pub source: Source,
    /// External referrer URL, if any (internal referrers are dropped).
    pub referrer: Option<String>,
    pub campaign: Campaign,
    pub ua: UaInfo,
    pub device: Device,
    pub width: Option<u32>,
    pub country: Option<String>,
    pub region: Option<String>,
    pub language: Option<String>,
}
