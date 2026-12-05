//! every fixture's invoices, line by line, to the cent, against a file in tests/golden.
//! a change to any amount, line, note or rounding shows up as a diff in review.
//! to write the files after an intended change: `PRICELAB_UPDATE_GOLDEN=1 cargo test -p pricelab-pricing --test golden`
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pricelab_pricing::{explain, fixtures, statement};
use std::path::PathBuf;

mod golden_contracts;

#[test]
fn every_fixture_matches_its_golden_file() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let update = std::env::var_os("PRICELAB_UPDATE_GOLDEN").is_some();
    let mut changed = vec![];
    for (c, usage, to) in fixtures::cases() {
        let s = statement(&c, &usage, to).unwrap();
        let doc = serde_json::json!({
            "contract": c,
            "usage": usage,
            "billed_through": to,
            "statement": s,
            "words": explain(&c, &usage, to).unwrap(),
        });
        let got = serde_json::to_string_pretty(&doc).unwrap() + "\n";
        let path = dir.join(format!("{}.json", c.id));
        if update {
            std::fs::write(&path, &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&path).unwrap_or_default();
        if want != got {
            changed.push(path.display().to_string());
        }
    }
    assert!(
        changed.is_empty(),
        "golden files differ (rerun with PRICELAB_UPDATE_GOLDEN=1 only for an intended change): {changed:?}"
    );
}

#[test]
fn a_golden_contract_reads_back_into_the_same_contract() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    for (c, ..) in fixtures::cases() {
        let text = std::fs::read_to_string(dir.join(format!("{}.json", c.id))).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let back: pricelab_pricing::Contract =
            serde_json::from_value(v["contract"].clone()).unwrap();
        assert_eq!(back, c);
    }
}

#[test]
fn every_stripe_gauge_case_matches_its_golden_file() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let update = std::env::var_os("PRICELAB_UPDATE_GOLDEN").is_some();
    let mut changed = vec![];
    for (c, usage, to) in fixtures::stripe_gauge_cases() {
        let doc = serde_json::json!({
            "contract": c,
            "usage": usage,
            "billed_through": to,
            "statement": statement(&c, &usage, to).unwrap(),
            "words": explain(&c, &usage, to).unwrap(),
        });
        let got = serde_json::to_string_pretty(&doc).unwrap() + "\n";
        let path = dir.join(format!("{}.json", c.id));
        if update {
            std::fs::write(&path, &got).unwrap();
            continue;
        }
        if std::fs::read_to_string(&path).unwrap_or_default() != got {
            changed.push(path.display().to_string());
        }
    }
    assert!(
        changed.is_empty(),
        "golden files differ (rerun with PRICELAB_UPDATE_GOLDEN=1 only for an intended change): {changed:?}"
    );
}
