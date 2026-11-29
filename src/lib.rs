// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pagemeter: self-hosted, privacy-friendly web analytics.
//!
//! See `docs/SPEC.md` for the specification this crate implements.

#![forbid(unsafe_code)]

pub mod accounts;
pub mod api;
pub mod auth;
pub mod bench;
pub mod bench_query;
pub mod bots;
pub mod classify;
pub mod cli;
pub mod config;
pub mod dashboard;
pub mod db;
pub mod export;
pub mod geo;
pub mod goals;
pub mod import;
pub mod ingest;
pub mod mail;
pub mod mcp;
pub mod metrics;
pub mod model;
pub mod normalize;
pub mod record;
pub mod segment;
pub mod server;
pub mod sites;
pub mod stats;
pub mod ua;
