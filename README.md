<p align="center"><img src="assets/brand/logo.svg" width="72" alt="Pagemeter logo"></p>

# Pagemeter

Self-hosted, privacy-friendly web analytics in one small binary and one
SQLite file, with a built-in MCP server so your AI assistant can answer
"where did traffic come from last week?" directly.

> **Status: in development.** Pagemeter 1.0 is a new implementation, written
> from scratch against the [specification](docs/SPEC.md). Nothing is released
> yet. The earlier 0.x line is archived at
> [Multiplier-Labs/pagemeter-legacy](https://github.com/Multiplier-Labs/pagemeter-legacy)
> and is unrelated code under a different licence.

## Goals

- **Privacy by construction**: no cookies, no fingerprinting, no IP addresses
  on disk; visitors are counted with a daily-rotating salted hash.
- **One binary, one file**: Rust and SQLite, no external services, and it runs
  on a small VPS.
- **Honest numbers**: every metric has a documented definition.
- **AI-native**: a read-only MCP server over Streamable HTTP and stdio, next
  to a REST API and a fast dashboard.

See [docs/SPEC.md](docs/SPEC.md) for the full specification and milestones.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.

The Pagemeter name and logos are not covered by these licences; see
[TRADEMARKS.md](TRADEMARKS.md).
