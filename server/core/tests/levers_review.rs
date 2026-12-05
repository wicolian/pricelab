//! the review fixes of the money levers (V1, V4, V5, V6, V10, V12): each case is a dollar
//! that was counted wrong or a $0 shown as checked, on the fictional business, to the cent.
//! every expected number is worked out by hand in the comments.

use pricelab_core::engine::{Qty, Rate};
use pricelab_core::levers::{
    self, discounts, fixtures::{demo_losers, Leaky, START}, found, ledger, margin, Basis, Checked, Discount, Lever, Preview, RunRow,
    Settings, UsageLine,
};
use pricelab_core::snapshot::DAY;
use std::collections::BTreeMap;

fn day(n: i64) -> i64 {
    START + n * DAY
}

fn run(customer: &str, d: i64, n: i64) -> RunRow {
    RunRow { customer: customer.into(), feature: "agent_run".into(), model: "astra-y".into(), day: day(d), runs: n, cost_micros: n * 500_000 }
}

/// Quellan's one billing period from 14:00 utc on day 0 to 14:00 utc on day 30, invoiced 54
/// agent runs at $0.40, and the records it is compared with
fn quellan_period(extra: &[RunRow]) -> (Leaky, Vec<RunRow>) {
    let mut biz = Leaky::new();
    biz.facts.usage_lines = vec![UsageLine {
        customer: "cus_quellan".into(),
        meter: "agent_run".into(),
        invoice: "in_cus_quellan_1".into(),
        period_start: day(0) + 14 * 3_600,
        period_end: day(30) + 14 * 3_600,
        quantity: Qty::units(54),
        rate: Some(Rate::cents(40)),
    }];
    let mut runs = vec![run("cus_quellan", 5, 18), run("cus_quellan", 15, 18), run("cus_quellan", 25, 18)];
    runs.extend_from_slice(extra);
    (biz, runs)
}

#[test]
fn v1_runs_on_the_day_after_a_period_ends_are_not_unbilled_usage() {
    // 30 runs on day 30 after 14:00 belong to the next period and are billed there. the day
    // bucket of day 30 starts before the period ends, so it may or may not be in it: only the
    // 54 runs on days wholly inside count, and 54 were invoiced. no gap
    let (biz, runs) = quellan_period(&[run("cus_quellan", 30, 30)]);
    let out = ledger::detect(&biz.snapshot, &biz.facts, &runs, &Settings::all_on(67.0, true)).unwrap();
    assert!(out.findings.is_empty(), "{:?}", out.findings.iter().map(|f| (&f.explanation, f.found_cents)).collect::<Vec<_>>());
    assert!(out.over_billed.is_empty());
}

#[test]
fn v1_a_gap_over_a_period_that_is_not_whole_days_is_the_least_it_can_be_and_an_estimate() {
    // 12 more runs on day 10, wholly inside: at least 66 recorded, 54 invoiced: 12 x $0.40 =
    // $4.80. the 30 runs of day 30 may belong to either period, so it is an estimate
    let (biz, runs) = quellan_period(&[run("cus_quellan", 10, 12), run("cus_quellan", 30, 30)]);
    let out = ledger::detect(&biz.snapshot, &biz.facts, &runs, &Settings::all_on(67.0, true)).unwrap();
    let got: Vec<(i64, Basis)> = out.findings.iter().map(|f| (f.found_cents, f.basis)).collect();
    assert_eq!(got, vec![(480, Basis::Estimate)]);
    assert!(out.findings[0].explanation.contains("partial days are left out"));
}

#[test]
fn v4_a_discount_that_started_after_its_term_counts_only_from_its_start() {
    // LAUNCH20 ($19.80 a month) put on Ostrick on day 80, after the term ended on day 45: only
    // 10 of Nov's 30 days count, $6.60. Oct had no discount at all
    let mut biz = Leaky::new();
    let t = biz.facts.terms.iter_mut().find(|t| t.customer == "cus_ostrick").unwrap();
    t.discounts[0].start = day(80);
    let snap = biz.costed().unwrap();
    let out = discounts::detect(&snap, &biz.facts, &Settings::all_on(67.0, true));
    let got: Vec<(String, i64)> = out.findings.iter().filter(|f| f.customer == "cus_ostrick").map(|f| (f.month_label.clone(), f.found_cents)).collect();
    assert_eq!(got, vec![("Nov".to_string(), 660)]);
}

fn free(duration: &str) -> Discount {
    Discount { coupon: "FREEBASE".into(), name: "FREEBASE".into(), percent_off_bps: Some(10_000), amount_off_cents: None, duration: duration.into(), start: day(-100), end: None }
}

/// Quellan (who uses AI every month) on a 100% coupon from day -100, past a 30 day trial
fn quellan_free(duration: &str, preview: Option<Preview>) -> Vec<(String, i64)> {
    let mut biz = Leaky::new();
    let t = biz.facts.terms.iter_mut().find(|t| t.customer == "cus_quellan").unwrap();
    t.discounts = vec![free(duration)];
    t.preview = preview;
    let snap = biz.costed().unwrap();
    let out = discounts::detect(&snap, &biz.facts, &Settings::all_on(67.0, true));
    out.findings.iter().filter(|f| f.customer == "cus_quellan").map(|f| (f.month_label.clone(), f.found_cents)).collect()
}

#[test]
fn v5_a_free_coupon_counts_what_it_takes_off_not_the_paid_add_on() {
    // the coupon covers the $200 base plan only; the $100 add-on is still billed. Stripe:
    // $300.00 without the coupon, $100.00 with it: the coupon takes $200.00 a month
    let got = quellan_free("forever", Some(Preview { with_discount_cents: 10_000, without_discount_cents: 30_000 }));
    assert_eq!(got, vec![("Sep".to_string(), 20_000), ("Oct".to_string(), 20_000), ("Nov".to_string(), 20_000)]);
}

#[test]
fn v5_a_free_coupon_with_no_preview_is_not_priced() {
    // with no preview, the list price of the whole plan ($300) is not what the coupon takes
    // off when it covers only some products: listed in the notes, not counted
    let mut biz = Leaky::new();
    let t = biz.facts.terms.iter_mut().find(|t| t.customer == "cus_quellan").unwrap();
    t.discounts = vec![free("forever")];
    let snap = biz.costed().unwrap();
    let out = discounts::detect(&snap, &biz.facts, &Settings::all_on(67.0, true));
    assert!(out.findings.iter().all(|f| f.customer != "cus_quellan"));
    assert!(out.status.notes.iter().any(|n| n.contains("Quellan Studio (FREEBASE)") && n.contains("not counted")), "{:?}", out.status.notes);
}

#[test]
fn v6_a_once_coupon_is_used_up_on_its_first_invoice() {
    // a `once` coupon has no end date in Stripe, but it applied to one invoice only
    let got = quellan_free("once", Some(Preview { with_discount_cents: 10_000, without_discount_cents: 30_000 }));
    assert_eq!(got, vec![]);
}

#[test]
fn v10_gaps_with_no_price_are_no_data_not_zero_checked() {
    // Quellan's 6 unbilled runs a month, on a meter with no flat per unit price
    let mut biz = Leaky::new();
    for l in &mut biz.facts.usage_lines {
        l.rate = None;
    }
    for m in &mut biz.facts.meters {
        m.rate = None;
    }
    let out = ledger::detect(&biz.snapshot, &biz.facts, &biz.runs, &Settings::all_on(67.0, true)).unwrap();
    assert!(out.findings.is_empty());
    assert_eq!(out.status.checked, Checked::NoData);
    assert!(out.status.reason.contains("gaps"), "{}", out.status.reason);
    let report = levers::Report { as_of: biz.snapshot.as_of, windows: biz.snapshot.windows.clone(), target_bps: 6_700, findings: vec![], statuses: vec![out.status], over_billed: vec![] };
    let money = found::money_found(&report, &BTreeMap::new()).unwrap();
    assert_eq!(money.levers[0].lever, Lever::Unbilled);
    assert_eq!(money.levers[0].monthly_cents, None);
}

#[test]
fn v12_below_target_but_not_losing_is_not_called_clean() {
    // Yarrow Labs billed $200 a month, $600 over 90 days, AI cost $349.45: not losing. at 67%
    // it may cost 0.33 x $600 = $198.00: $151.45 short, $50.48 a month
    let mut snap = demo_losers();
    snap.customers.retain(|c| c.name == "Yarrow Labs");
    for m in &mut snap.customers[0].months {
        m.billed_cents = 20_000;
    }
    let out = margin::detect(&snap, &Settings::all_on(67.0, false)).unwrap();
    let report = levers::Report { as_of: snap.as_of, windows: snap.windows.clone(), target_bps: 6_700, findings: out.findings, statuses: vec![out.status], over_billed: vec![] };
    let money = found::money_found(&report, &BTreeMap::new()).unwrap();
    assert_eq!(money.monthly_cents, Some(0));
    assert_eq!(money.headline, "No money lost found. 1 customer is below your 67% target: $50.48 a month to reach it, not counted.");
}

/// a term on a yearly plan, built from its json as the reader would send it
fn yearly(t: &levers::Terms, discounts: Vec<Discount>, preview: Preview) -> levers::Terms {
    let mut v = serde_json::to_value(t).unwrap();
    v["discounts"] = serde_json::to_value(discounts).unwrap();
    v["preview"] = serde_json::to_value(preview).unwrap();
    // $2,400 a year: $200 a month at list price
    v["list_month_cents"] = serde_json::json!(20_000);
    v["not_monthly"] = serde_json::json!("every 12 months");
    serde_json::from_value(v).unwrap()
}

#[test]
fn v13_a_yearly_plan_preview_is_a_whole_year_and_never_counted_as_a_month() {
    // both plans bill $2,400 once a year. Stripe's next invoice preview is the next yearly
    // invoice, so `without - with` is a year of discount: $2,400 off on the free coupon and
    // $480 off on LAUNCH20. counted as a month it would be 12x, and Confirmed. it is not
    // counted at all: the customers are listed in the notes
    let mut biz = Leaky::new();
    for t in &mut biz.facts.terms {
        *t = match t.customer.as_str() {
            "cus_quellan" => yearly(t, vec![free("forever")], Preview { with_discount_cents: 0, without_discount_cents: 240_000 }),
            "cus_ostrick" => {
                let d = t.discounts.clone();
                yearly(t, d, Preview { with_discount_cents: 192_000, without_discount_cents: 240_000 })
            }
            _ => t.clone(),
        };
    }
    // no trial customer: so the lever has nothing else to show
    biz.facts.terms.retain(|t| t.customer != "cus_delvane");
    let snap = biz.costed().unwrap();
    let out = discounts::detect(&snap, &biz.facts, &Settings::all_on(67.0, true));
    let got: Vec<(&str, i64, Basis)> = out.findings.iter().map(|f| (f.customer.as_str(), f.found_cents, f.basis)).collect();
    assert_eq!(got, vec![]);
    assert_eq!(out.status.checked, Checked::NoData, "{:?}", out.status);
    for who in ["(FREEBASE): billed every 12 months; not counted yet", "(LAUNCH20): billed every 12 months; not counted yet"] {
        assert!(out.status.notes.iter().any(|n| n.contains(who)), "{who}: {:?}", out.status.notes);
    }
}
