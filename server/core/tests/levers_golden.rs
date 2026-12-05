//! the five money levers on a fictional business, end to end through the core's own seams
//! (billing source, cost store, run store, lever source), to the cent.
//!
//! the expected cents are worked out by hand in the comments, not read back from the code.
//! the golden file keeps the words and every finding stable; set `PRICELAB_BLESS=1` to rewrite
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

    // L1, over the 90 days: Varnow billed 3 x $99 = $297, cost 3 x 100 x $1.20 = $360: a loss
    // of $63.00. Delvane is trialing: billed $0, cost 3 x 40 x $0.05 = $6.00, all of it lost.
    let margin: Vec<_> = report.findings.iter().filter(|f| f.lever == Lever::Margin).map(|f| (f.customer.as_str(), f.found_cents)).collect();
    assert_eq!(margin, vec![("cus_varnow", 6_300), ("cus_delvane", 600)]);
    // short of target, shown only: Varnow 360 - 0.33 x 297 = $261.99, Delvane $6.00:
    // $267.99 over 2 customers, $89.33 a month (rounded down)
    let l1 = report.statuses.iter().find(|s| s.lever == Lever::Margin).unwrap();
    let short = l1.short_of_target.unwrap();
    assert_eq!((short.trailing_cents, short.monthly_cents, short.customers), (26_799, 8_933, 2));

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

    // money found, one dollar one lever, per customer over the window:
    // Varnow: loss $63.00, the $210.00 model saving closes all of it: L1 counts $0, L12 $210
    // Delvane: the trial's $466.67 of revenue covers the $6.00 loss: L1 counts $0
    // trailing = 210 + 2 x 2.40 + 9.90 + 19.80 + 66.67 + 2 x 200 + 8.00 = $719.17
    assert_eq!(money.trailing_cents, Some(71_917));
    assert_eq!(money.months, 3);
    // a month, per lever and customer, rounded down: Quellan 480/3 = 160, Ostrick 2,970/3 =
    // 990, Delvane 46,667/3 = 15,555, Morrow 800/3 = 266, Varnow 21,000/3 = 7,000: $239.71
    assert_eq!(money.monthly_cents, Some(23_971));
    assert_eq!(money.recovered_cents, 0);
    assert_eq!(money.headline, "pricelab found $239.71 a month. $0.00 recovered so far.");
    let line = |l: Lever| money.levers.iter().find(|x| x.lever == l).unwrap();
    assert_eq!(line(Lever::Margin).trailing_cents, Some(0));
    assert_eq!(line(Lever::Margin).short_of_target.map(|s| s.monthly_cents), Some(8_933));
    assert_eq!(line(Lever::ModelSavings).trailing_cents, Some(21_000));
    assert_eq!(line(Lever::Discounts).trailing_cents, Some(49_637));
    assert_eq!(line(Lever::Unbilled).trailing_cents, Some(480));
    assert_eq!(line(Lever::Unpaid).trailing_cents, Some(800));
    // confirmed: the invoiced gaps (160 a month), Ostrick's Stripe previewed months (990),
    // Morrow's cost from exact records (266): $14.16 a month; the rest is estimate
    assert_eq!(money.confirmed_monthly_cents, 1_416);
    assert_eq!(money.confirmed_monthly_cents + money.estimate_monthly_cents, 23_971);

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
    // without the trial's revenue, Delvane's $6.00 loss now counts in L1
    assert_eq!(money.levers.iter().find(|l| l.lever == Lever::Margin).unwrap().trailing_cents, Some(600));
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
    assert_eq!(money.trailing_cents, Some(71_917 - 1_980));
    assert_eq!(money.recovered_cents, 800);
    // Ostrick's discount line drops to 990 / 3 = 330 a month: $233.11
    assert_eq!(money.headline, "pricelab found $233.11 a month. $8.00 recovered so far.");
}

#[test]
fn the_demo_loss_is_2217_14_a_month_and_short_of_target_is_shown_not_counted() {
    // the public demo's seven losing customers. each loss divided by 3, rounded down:
    // 1,834.49 + 96.48 + 94.55 + 94.31 + 39.95 + 38.99 + 18.37 = $2,217.14 a month, the demo's
    // `leak_per_month` (the 90 day total $6,651.48 divided by 3 without per customer rounding
    // would be $2,217.16)
    let snap = levers::fixtures::demo_losers();
    let out = levers::margin::detect(&snap, &Settings::all_on(67.0, false)).unwrap();
    let losses: Vec<i64> = out.findings.iter().map(|f| f.found_cents).collect();
    assert_eq!(losses, vec![550_349, 28_945, 28_367, 28_293, 11_985, 11_697, 5_512]);
    let report = levers::Report { as_of: snap.as_of, windows: snap.windows.clone(), target_bps: 6_700, findings: out.findings, statuses: vec![out.status], over_billed: vec![] };
    let money = found::money_found(&report, &BTreeMap::new()).unwrap();
    assert_eq!(money.trailing_cents, Some(665_148));
    assert_eq!(money.monthly_cents, Some(221_714));
    assert_eq!(money.headline, "pricelab found $2,217.14 a month. $0.00 recovered so far.");
    // split cost on the demo: every dollar is an estimate
    assert_eq!(money.estimate_monthly_cents, 221_714);
    // short of target for these seven at 67%: cost - 0.33 x billed, summed: $15,214.08,
    // $5,071.36 a month. shown under L1, not in the headline
    let short = money.levers[0].short_of_target.unwrap();
    assert_eq!((short.trailing_cents, short.monthly_cents, short.customers), (1_521_408, 507_136, 7));
}
