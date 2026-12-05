//! the five money levers on a fictional business, end to end through the core's own seams
//! (billing source, cost store, run store, lever source), to the cent.
//!
//! the expected cents are worked out by hand in the comments, not read back from the code.
//! the golden file keeps the words and every finding stable; set PRICELAB_BLESS=1 to rewrite
//! it after a deliberate change, and read the diff.

use pricelab_core::levers::{
    self, found, fixtures::{ready, Leaky}, Basis, Checked, Inputs, Lever, LeverSource, RunStore, Settings,
};
use std::collections::BTreeMap;

fn run(settings: &Settings) -> (levers::Report, found::MoneyFound) {
    let biz = Leaky::new();
    let snap = biz.costed().unwrap();
    let facts = ready(biz.facts(&snap)).unwrap();
    let runs = biz.runs_between(snap.windows[0].start, snap.windows[2].end).unwrap();
    let report = levers::detect(&Inputs { snap: &snap, facts: &facts, runs: &runs, costs: &biz, settings }).unwrap();
    let money = found::money_found(&report, &BTreeMap::new()).unwrap();
    (report, money)
}

fn cents(report: &levers::Report, lever: Lever) -> Vec<(String, i64)> {
    report.findings.iter().filter(|f| f.lever == lever).map(|f| (f.month_label.clone(), f.found_cents)).collect::<Vec<_>>()
}

fn sorted(mut v: Vec<(String, i64)>) -> Vec<(String, i64)> {
    v.sort();
    v
}

#[test]
fn every_lever_finds_its_leak_to_the_cent() {
    let (report, money) = run(&Settings::all_on(67.0, true));

    // L1: Varnow billed $99, cost 100 x $1.20 = $120 a month. 120 - 0.33 x 99 = $87.33.
    // Delvane is trialing: billed $0, cost 40 x $0.05 = $2.00 a month, all of it short.
    let margin: Vec<_> = report.findings.iter().filter(|f| f.lever == Lever::Margin).map(|f| (f.customer.as_str(), f.found_cents)).collect();
    assert_eq!(margin.iter().filter(|(c, _)| *c == "cus_varnow").map(|(_, v)| *v).collect::<Vec<_>>(), vec![8_733; 3]);
    assert_eq!(margin.iter().filter(|(c, _)| *c == "cus_delvane").map(|(_, v)| *v).collect::<Vec<_>>(), vec![200; 3]);
    assert_eq!(margin.len(), 6);

    // L4: Quellan recorded 60 runs, the meter and the invoice show 54, in Sep and Oct (the two
    // invoiced periods). 6 x $0.40 = $2.40 each, confirmed (records and an invoice line).
    assert_eq!(sorted(cents(&report, Lever::Unbilled)), vec![("Oct".into(), 240), ("Sep".into(), 240)]);
    assert!(report.findings.iter().filter(|f| f.lever == Lever::Unbilled).all(|f| f.basis == Basis::Confirmed));

    // L5 + L11: Ostrick's 20% was agreed until 16 Oct (day 45). Stripe preview $99.00 vs $79.20:
    // $19.80 a month. Oct is half past the term: $9.90; Nov: $19.80.
    // Delvane's trial runs 120 days from 22 Aug; a normal 30 day trial ended 21 Sep (day 20):
    // Sep 10 of 30 days x $200 = $66.67, Oct and Nov $200.00.
    let disc = sorted(cents(&report, Lever::Discounts));
    assert_eq!(disc, vec![("Nov".into(), 1_980), ("Nov".into(), 20_000), ("Oct".into(), 990), ("Oct".into(), 20_000), ("Sep".into(), 6_667)]);

    // L10: Morrow is past due since day 70 on $99; chat records on days 75 and 85 in Nov,
    // 10 runs x $0.40 each: $8.00 of AI after the due date.
    assert_eq!(cents(&report, Lever::Unpaid), vec![("Nov".into(), 800)]);

    // L12: the workspace runs agent runs on astra-y at $0.50 (180 runs) and opus-x at $1.20.
    // Varnow's 100 opus-x runs a month on astra-y: 100 x $0.70 = $70.00, only while it loses money.
    assert_eq!(cents(&report, Lever::ModelSavings), vec![("Sep".into(), 7_000), ("Oct".into(), 7_000), ("Nov".into(), 7_000)]);

    for s in &report.statuses {
        assert_eq!(s.checked, Checked::Found, "{:?} should have found its leak: {}", s.lever, s.reason);
    }

    // money found, one dollar one lever, per customer month:
    // Varnow: gap $87.33, saving $70.00 closes part of it: margin counts $17.33, saving $70.00
    // Delvane: the trial's $200 (or $66.67) of revenue covers the $2.00 gap: margin counts $0
    // trailing = 3 x 17.33 + 3 x 70 + 2 x 2.40 + 9.90 + 19.80 + 66.67 + 2 x 200 + 8.00 = $771.16
    assert_eq!(money.trailing_cents, Some(77_116));
    assert_eq!(money.months, 3);
    // $771.16 / 3 = $257.0533 a month
    assert_eq!(money.monthly_cents, Some(25_705));
    assert_eq!(money.recovered_cents, 0);
    assert_eq!(money.headline, "pricelab found $257.05 a month. $0.00 recovered so far.");
    let line = |l: Lever| money.levers.iter().find(|x| x.lever == l).unwrap();
    assert_eq!(line(Lever::Margin).trailing_cents, Some(5_199));
    assert_eq!(line(Lever::ModelSavings).trailing_cents, Some(21_000));
    assert_eq!(line(Lever::Discounts).trailing_cents, Some(49_637));
    assert_eq!(line(Lever::Unbilled).trailing_cents, Some(480));
    assert_eq!(line(Lever::Unpaid).trailing_cents, Some(800));
    // confirmed: the two invoiced gaps ($4.80), Ostrick's Stripe previewed months ($29.70),
    // Morrow's cost from exact records ($8.00), Varnow's margin on exact records ($51.99):
    // $94.49 / 3 = $31.50 a month; the rest is estimate
    assert_eq!(money.confirmed_monthly_cents, 3_150);
    assert_eq!(money.confirmed_monthly_cents + money.estimate_monthly_cents, 25_705);

    golden(&report, &money);
}

fn golden(report: &levers::Report, money: &found::MoneyFound) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/levers.json");
    let now = serde_json::json!({
        "findings": report.findings.iter().map(|f| serde_json::json!({
            "id": f.id, "lever": f.lever, "found_cents": f.found_cents, "basis": f.basis,
            "explanation": f.explanation, "action": f.action.kind,
        })).collect::<Vec<_>>(),
        "money_found": money,
    });
    let text = serde_json::to_string_pretty(&now).unwrap() + "\n";
    if std::env::var("PRICELAB_BLESS").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &text).unwrap();
    }
    let want = std::fs::read_to_string(&path).expect("tests/golden/levers.json is missing: run once with PRICELAB_BLESS=1 and read it");
    assert_eq!(text, want, "the levers output changed; if on purpose, rerun with PRICELAB_BLESS=1 and review the diff");
}

#[test]
fn a_lever_with_no_data_says_so_and_never_shows_zero() {
    let biz = Leaky::new();
    let mut snap = biz.costed().unwrap();
    // no ai cost anywhere, no records, subscriptions not read
    for c in &mut snap.customers {
        for m in &mut c.months {
            m.cost_micros = 0;
        }
    }
    let facts = levers::Facts::default();
    let report = levers::detect(&Inputs { snap: &snap, facts: &facts, runs: &[], costs: &biz, settings: &Settings::all_on(67.0, true) }).unwrap();
    let money = found::money_found(&report, &BTreeMap::new()).unwrap();
    assert!(report.findings.is_empty());
    for l in &money.levers {
        assert_eq!(l.checked, Checked::NoData, "{:?}", l.lever);
        assert_eq!(l.monthly_cents, None, "{:?} must not show $0 as if it had looked", l.lever);
        assert!(l.fix.is_some());
    }
    assert_eq!(money.monthly_cents, None);
    assert!(money.headline.starts_with("pricelab has not checked anything yet"));
}

#[test]
fn a_switched_off_lever_is_off_not_clean() {
    let mut s = Settings::all_on(67.0, true);
    s.enabled.remove(&Lever::Discounts);
    let (report, money) = run(&s);
    assert!(report.findings.iter().all(|f| f.lever != Lever::Discounts));
    let line = money.levers.iter().find(|l| l.lever == Lever::Discounts).unwrap();
    assert_eq!(line.checked, Checked::Off);
    assert_eq!(line.monthly_cents, None);
    // without the trial's revenue, Delvane's $2.00 margin gap now counts: 3 x $2.00 more
    assert_eq!(money.levers.iter().find(|l| l.lever == Lever::Margin).unwrap().trailing_cents, Some(5_199 + 600));
}

#[test]
fn a_dismissed_finding_counts_nothing_and_recovered_never_exceeds_found() {
    let (report, _) = run(&Settings::all_on(67.0, true));
    let ost = report.findings.iter().find(|f| f.customer == "cus_ostrick" && f.month == 2).unwrap();
    let mor = report.findings.iter().find(|f| f.lever == Lever::Unpaid).unwrap();
    let marks = BTreeMap::from([
        (ost.id.clone(), found::Mark { state: found::State::Dismissed, recovered_cents: 0 }),
        // more than was found: the extra is not counted
        (mor.id.clone(), found::Mark { state: found::State::Recovered, recovered_cents: 5_000 }),
    ]);
    let money = found::money_found(&report, &marks).unwrap();
    assert_eq!(money.trailing_cents, Some(77_116 - 1_980));
    assert_eq!(money.recovered_cents, 800);
    assert_eq!(money.headline, "pricelab found $250.45 a month. $8.00 recovered so far.");
}
