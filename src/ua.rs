// SPDX-License-Identifier: MIT OR Apache-2.0

//! Browser, system and device detection (SPEC §5.4).

/// Low-entropy client hints sent by Chromium-based browsers.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClientHints<'a> {
    /// `Sec-CH-UA`, e.g. `"Chromium";v="130", "Google Chrome";v="130", "Not?A_Brand";v="99"`.
    pub ua: Option<&'a str>,
    /// `Sec-CH-UA-Mobile`, `?0` or `?1`.
    pub mobile: Option<&'a str>,
    /// `Sec-CH-UA-Platform`, e.g. `"Windows"`.
    pub platform: Option<&'a str>,
}

/// Browser and system families with major versions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UaInfo {
    /// e.g. `Chrome`, `Firefox`, `Safari`, `Edge`; `Other` if unknown.
    pub browser: String,
    /// Major version, e.g. `130`.
    pub browser_version: Option<String>,
    /// e.g. `Windows`, `macOS`, `iOS`, `Android`, `Linux`; `Other` if unknown.
    pub system: String,
    /// Major version, e.g. `17` for iOS 17.4.
    pub system_version: Option<String>,
}

/// Parse a user agent string, refined by client hints when present.
pub fn parse(_user_agent: &str, _hints: &ClientHints<'_>) -> UaInfo {
    todo!("implemented in the UA work package")
}
