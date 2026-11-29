// SPDX-License-Identifier: MIT OR Apache-2.0

//! The golden tests (see tests/golden.rs) with every closed day compacted
//! into columnar segments: the numbers must be identical.

/// Compact days into segments while recording.
const COMPACT: bool = true;

include!("golden/body.rs");
