// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bot detection (SPEC §4.7), driven by `data/bots.toml`.

/// True when the user agent is empty or belongs to a crawler, monitoring
/// service, link-preview fetcher, headless browser or HTTP library.
pub fn is_bot(_user_agent: &str) -> bool {
    todo!("implemented in the bot-detection work package")
}
