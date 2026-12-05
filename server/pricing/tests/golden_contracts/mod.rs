//! Contract terms are fictional except for the anonymised enterprise shape.
//! The tests check hand-calculated amounts before comparing or writing snapshots.

use chrono::NaiveDate;
use pricelab_pricing::fixtures::{self, day, usage};
use pricelab_pricing::{
    Anchor, Cents, Charge, Commit, Contract, Counts, LineKind, Minimum, Override, Price, Qty, Rate,
    Statement, TierMode, Usage, Window, explain, statement,
};
use serde_json::json;
use std::path::Path;

fn assert_golden(c: &Contract, usage: &[Usage], to: NaiveDate, s: &Statement) {
    let doc = json!({
        "contract": c,
        "usage": usage,
        "billed_through": to,
        "statement": s,
        "words": explain(c, usage, to).unwrap(),
    });
    let generated = serde_json::to_string_pretty(&doc).unwrap() + "\n";
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{}.json", c.id));
    if std::env::var_os("PRICELAB_UPDATE_GOLDEN").is_some() {
        std::fs::write(path, generated).unwrap();
    } else {
        let saved = std::fs::read_to_string(path).unwrap();
        assert_eq!(saved, generated, "golden file for {}", c.id);
    }
}

fn totals(s: &Statement) -> Vec<Cents> {
    s.invoices.iter().map(|i| i.total).collect()
}

fn metered(id: &str, customer: &str, rate: &str) -> Contract {
    let mut c = fixtures::volume_tiers();
    c.id = id.into();
    c.customer = customer.into();
    c.list.charges[0].price = Price::PerUnit {
        rate: Rate::dollars(rate).unwrap(),
    };
    c
}

fn platform_fee(amount: Cents) -> Charge {
    Charge {
        id: "platform".into(),
        label: "Platform fee".into(),
        unit: None,
        price: Price::Flat { amount },
        included: None,
        cap: None,
        per_tenant: false,
    }
}

#[test]
fn enterprise_annual_band_crosses_on_cumulative_usage_without_changing_the_bill() {
    let mut c = fixtures::enterprise();
    c.id = "contract-enterprise-cumulative-band".into();
    let u = [
        usage(day(2026, 4, 30), "api_requests", "t01", 4_500_000),
        usage(day(2026, 5, 31), "api_requests", "t02", 3_022_500),
    ];
    let to = day(2026, 7, 1);
    let s = statement(&c, &u, to).unwrap();
    // 15,000 requests per unit and $0.90 less 10% = $0.81 per unit.
    // April: 300 units x $0.81 = $243.00. May: 201.5 x $0.81 = $163.215 -> $163.22.
    // May crosses 500 year-to-date units (300 + 201.5) at the same rate. June: $0.00.
    assert_eq!(totals(&s), [24_300, 16_322, 0]);
    assert_eq!(s.total, 40_622);
    assert_eq!(s.invoices[0].issued_on, day(2026, 5, 1));
    assert_eq!(s.invoices[1].issued_on, day(2026, 6, 1));
    assert!(s.invoices[0].notes[0].contains("300 units, in the 500 units a year band"));
    assert!(s.invoices[1].notes[0].contains("501.5 units, in the 2,000 units a year band"));
    assert_golden(&c, &u, to, &s);
}

fn annual_commit() -> (Contract, [Usage; 4], NaiveDate) {
    let mut c = metered("contract-annual-commit", "Brindle Quill Labs", "0.02");
    let to = day(2027, 1, 1);
    c.end = Some(to);
    c.billing.every_months = 3;
    c.commit = Some(Commit {
        years: vec![100_000],
        counts: Counts::Usage,
    });
    let u = [
        usage(day(2026, 2, 10), "calls", "", 12_345),
        usage(day(2026, 5, 10), "calls", "", 6_789),
        usage(day(2026, 8, 10), "calls", "", 1_111),
        usage(day(2026, 11, 10), "calls", "", 15_555),
    ];
    (c, u, to)
}

#[test]
fn quarterly_usage_counts_against_the_annual_commit_before_the_true_up() {
    let (c, u, to) = annual_commit();
    let s = statement(&c, &u, to).unwrap();
    // At $0.02 per call the four quarters are $246.90, $135.78, $22.22 and $311.10.
    // The usage invoices reduce the $1,000 commitment by $716.00.
    // Year-end true-up: $284.00. The last invoice is $311.10 + $284.00 = $595.10.
    assert_eq!(totals(&s), [24_690, 13_578, 2_222, 59_510]);
    let last = s.invoices.last().unwrap();
    assert_eq!(last.issued_on, to);
    let true_up = last.lines.last().unwrap();
    assert_eq!((true_up.kind, true_up.amount), (LineKind::TrueUp, 28_400));
    assert_eq!(s.total, 100_000);
    assert_golden(&c, &u, to, &s);
}

#[test]
#[ignore = "engine has no prepaid monetary balance to offset usage under an annual commit"]
fn annual_commit_draws_down_upfront_dollars_and_still_trues_up() {
    let (c, u, to) = annual_commit();
    // Proposed input field. The current contract reader has no prepaid commit amount.
    let mut input = serde_json::to_value(c).unwrap();
    input["commit"]["prepaid"] = json!(50_000);
    let c = serde_json::from_value(input).unwrap();
    let s = statement(&c, &u, to).unwrap();
    // Collect $500.00 upfront. The first three quarters consume $404.90 of that balance.
    // The final $311.10 usage consumes the remaining $95.10, leaving $216.00 due.
    // All $716.00 of rated usage counts, so the $284.00 true-up brings that invoice to $500.00.
    let billed: Vec<_> = s
        .invoices
        .iter()
        .filter(|i| i.total != 0)
        .map(|i| (i.issued_on, i.total))
        .collect();
    assert_eq!(billed, [(day(2026, 1, 1), 50_000), (to, 50_000)]);
    let true_up = s.invoices.last().unwrap().lines.last().unwrap();
    assert_eq!((true_up.kind, true_up.amount), (LineKind::TrueUp, 28_400));
    assert_eq!(s.total, 100_000);
}

#[test]
fn ramp_resets_the_commit_and_rate_after_a_year_that_met_its_target() {
    let mut c = fixtures::ramped_commit();
    c.id = "contract-ramped-commit".into();
    c.billing.every_months = 12;
    c.billing.anchor = Anchor::Anniversary;
    let to = day(2028, 7, 1);
    let u = [
        usage(day(2027, 6, 30), "jobs", "", 240_000),
        usage(day(2027, 7, 1), "jobs", "", 399_999),
    ];
    let s = statement(&c, &u, to).unwrap();
    // Year 1: 240,000 x $0.05 = $12,000.00, exactly the commit. No true-up.
    // Year 2: 399,999 x $0.045 = $17,999.955 -> $17,999.96. The $18,000 commit needs $0.04.
    assert_eq!(totals(&s), [1_200_000, 1_800_000]);
    let first = &s.invoices[0];
    assert_eq!(first.issued_on, day(2027, 7, 1));
    assert_eq!(first.lines.len(), 1);
    let second = &s.invoices[1];
    assert_eq!(second.issued_on, to);
    assert_eq!(second.lines[0].amount, 1_799_996);
    assert_eq!(
        (second.lines[1].kind, second.lines[1].amount),
        (LineKind::TrueUp, 4)
    );
    assert_eq!(s.total, 3_000_000);
    assert_golden(&c, &u, to, &s);
}

#[test]
fn prepaid_credits_spend_the_oldest_grant_and_expiry_creates_overage() {
    let mut c = fixtures::prepaid_credits();
    c.id = "contract-credits-expiry-overage".into();
    c.credits.as_mut().unwrap().max_balance = None;
    let u = [
        usage(day(2026, 1, 10), "credits_used", "", 250),
        usage(day(2026, 2, 10), "credits_used", "", 500),
        usage(day(2026, 3, 10), "credits_used", "", 2_105),
    ];
    let to = day(2026, 4, 1);
    let s = statement(&c, &u, to).unwrap();
    // Each month costs $100 for 1,000 credits. January leaves 750. February uses 500
    // from January first and leaves 250 of January's grant plus 1,000 from February.
    // March expires the 250 and adds 1,000. Of 2,105 used, 105 x $0.12 = $12.60 due April 1.
    assert_eq!(totals(&s), [10_000, 10_000, 10_000, 1_260]);
    assert_eq!(
        s.invoices[2].credits.as_ref().unwrap().balance,
        Qty::units(1_250)
    );
    let last = s.invoices.last().unwrap();
    assert_eq!(last.issued_on, to);
    let credits = last.credits.as_ref().unwrap();
    assert_eq!(credits.expired, Qty::units(250));
    assert_eq!(credits.used, Qty::units(2_000));
    assert_eq!(credits.balance, Qty::units(0));
    assert_eq!(last.lines[0].quantity, Qty::units(105));
    assert_eq!(s.total, 31_260);
    assert_golden(&c, &u, to, &s);
}

#[test]
fn a_mid_period_upgrade_prorates_each_fee_to_its_service_days() {
    let mut c = fixtures::volume_tiers();
    c.id = "contract-upgrade-proration".into();
    c.customer = "Fallow Kite Systems".into();
    c.list.units.clear();
    c.list.charges = vec![platform_fee(9_900)];
    c.overrides = vec![Override::Amount {
        charge: "platform".into(),
        amount: 17_900,
        window: Window {
            from: Some(day(2026, 1, 19)),
            ..Window::default()
        },
    }];
    let to = day(2026, 3, 1);
    let s = statement(&c, &[], to).unwrap();
    // January 1 through 18: $99 x 18/31 -> $57.48. January 19 through 31:
    // $179 x 13/31 -> $75.06. Rounded line totals sum to $132.54. February is $179.00.
    let january = &s.invoices[0];
    assert_eq!(
        january.lines.iter().map(|l| l.amount).collect::<Vec<_>>(),
        [5_748, 7_506]
    );
    assert_eq!(january.lines[0].end, day(2026, 1, 19));
    assert_eq!(january.lines[1].start, day(2026, 1, 19));
    assert_eq!(totals(&s), [13_254, 17_900]);
    assert_eq!(s.total, 31_154);
    assert_golden(&c, &[], to, &s);
}

#[test]
fn one_agreement_can_be_rated_as_independent_eur_and_inr_statements() {
    let u = [usage(day(2026, 1, 6), "calls", "", 123)];
    let to = day(2026, 2, 1);
    // Same agreement and usage, separately denominated charges. 123 x EUR 0.37 = EUR 45.51.
    // 123 x INR 6.25 = INR 768.75. The statement amounts are euro cents and paise.
    for (currency, rate, expect) in [("eur", "0.37", 4_551), ("inr", "6.25", 76_875)] {
        let mut c = metered(
            &format!("contract-nacre-regional-{currency}"),
            "Nacre Loom Analytics",
            rate,
        );
        c.list.currency = currency.into();
        let s = statement(&c, &u, to).unwrap();
        assert_eq!(s.currency, currency);
        assert_eq!(s.invoices[0].lines[0].amount, expect);
        assert_eq!(totals(&s), [expect]);
        assert_eq!(s.total, expect);
        // The structured amounts carry the statement currency. Legacy explanation text uses '$'.
        assert_golden(&c, &u, to, &s);
    }
}

#[test]
#[ignore = "engine has one currency per statement and no currencies on individual lines"]
fn a_mixed_currency_invoice_keeps_eur_and_inr_lines_and_totals() {
    let mut c = metered("contract-nacre-regional", "Nacre Loom Analytics", "0.37");
    c.list.currency = "eur".into();
    let mut inr = c.list.charges[0].clone();
    inr.id = "regional".into();
    inr.label = "Regional API calls".into();
    inr.price = Price::PerUnit {
        rate: Rate::dollars("6.25").unwrap(),
    };
    c.list.charges.push(inr);
    // Proposed per-charge currency fields. The current contract reader ignores them.
    let mut input = serde_json::to_value(c).unwrap();
    input["list"]["charges"][0]["currency"] = json!("eur");
    input["list"]["charges"][1]["currency"] = json!("inr");
    let c = serde_json::from_value(input).unwrap();
    let u = [usage(day(2026, 1, 6), "calls", "", 123)];
    let s = statement(&c, &u, day(2026, 2, 1)).unwrap();
    let invoice = serde_json::to_value(&s.invoices[0]).unwrap();
    // 123 x EUR 0.37 = EUR 45.51 and 123 x INR 6.25 = INR 768.75.
    // The two line amounts need currency tags and separate subtotals, without conversion.
    let lines: Vec<_> = invoice["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| json!([l["currency"], l["amount"]]))
        .collect();
    assert_eq!(lines, [json!(["eur", 4_551]), json!(["inr", 76_875])]);
    assert_eq!(
        invoice["totals_by_currency"],
        json!({"eur": 4_551, "inr": 76_875})
    );
}

#[test]
fn a_minimum_counts_the_platform_fee_and_usage_and_bills_usage_above_it() {
    let mut c = metered("contract-minimum-overage", "Mallow Antler Research", "0.03");
    c.list.charges.push(platform_fee(6_000));
    c.minimum = Some(Minimum {
        per_period: 12_000,
        counts: Counts::All,
    });
    let to = day(2026, 4, 1);
    let u = [
        usage(day(2026, 1, 20), "calls", "", 1_999),
        usage(day(2026, 2, 20), "calls", "", 2_000),
        usage(day(2026, 3, 20), "calls", "", 2_001),
    ];
    let s = statement(&c, &u, to).unwrap();
    // $60 platform + (1,999 / 2,000 / 2,001 calls x $0.03) gives $119.97, $120.00, $120.03.
    // The $120 minimum adds $0.03 in January, zero at the floor and zero above it.
    assert_eq!(totals(&s), [12_000, 12_000, 12_003]);
    let top_up = s.invoices[0].lines.last().unwrap();
    assert_eq!((top_up.kind, top_up.amount), (LineKind::Minimum, 3));
    assert_eq!(s.invoices[1].lines.len(), 2);
    assert_eq!(s.invoices[2].lines.len(), 2);
    assert_eq!(s.total, 36_003);
    assert_golden(&c, &u, to, &s);
}

#[test]
fn graduated_and_volume_apply_the_same_tier_rates_to_different_quantities() {
    let mut c = fixtures::volume_tiers();
    c.customer = "Pebble Frond Compute".into();
    let u = [usage(day(2026, 1, 6), "calls", "", 125_003)];
    let to = day(2026, 2, 1);
    // Volume: 125,003 x $0.006 = $750.018 -> $750.02.
    // Graduated: 10,000 x $0.010 + 90,000 x $0.008 + 25,003 x $0.006
    // = $100 + $720 + $150.018 = $970.018 -> $970.02.
    for (tag, tier_mode, expect) in [
        ("volume", TierMode::Volume, 75_002),
        ("graduated", TierMode::Graduated, 97_002),
    ] {
        c.id = format!("contract-tiers-{tag}");
        if let Price::Tiered { mode, .. } = &mut c.list.charges[0].price {
            *mode = tier_mode;
        }
        let s = statement(&c, &u, to).unwrap();
        assert_eq!(s.invoices[0].lines[0].amount, expect);
        assert_eq!(totals(&s), [expect]);
        assert_eq!(s.total, expect);
        assert_golden(&c, &u, to, &s);
    }
}
