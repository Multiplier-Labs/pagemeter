// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs the dashboard's QR encoder self-check (tests/js/qr_test.mjs) with
//! Node.js, which decodes every generated symbol back. Skipped with a notice
//! when `node` isn't installed; the dashboard itself needs no Node.

use std::process::Command;

#[test]
fn qr_encoder_round_trips() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js/qr_test.mjs");
    let out = match Command::new("node").arg(script).output() {
        Ok(o) => o,
        Err(_) => {
            eprintln!("skipping QR self-check: node isn't on PATH");
            return;
        }
    };
    assert!(
        out.status.success(),
        "QR self-check failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
