//! Public-engine forecast contracts with independent cent and date expectations.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use chrono::{Months, NaiveDate};
use pricelab_pricing::{
    Contract, Qty,
    forecast::{Confidence, Input, Month, Range, ReasonKind, finding_parts::ImpactBasis, forecast},
};
use proptest::prelude::*;
use serde_json::json;

fn date(value: &str) -> NaiveDate {
    value.parse().unwrap()
}

fn contract() -> Contract {
    serde_json::from_value(json!({
        "id": "contract_amber", "customer": "Amber Kite", "start": "2026-09-01",
        "initial_term_end": "2027-01-16",
        "list": {
            "id": "amber_plan", "name": "Amber plan",
            "units": [{"id":"job", "name":"job", "source":{"kind":"meter", "meter":"jobs"}}],
            "charges": [
                {"id":"base", "label":"Base", "price":{"kind":"flat","amount":10000}},
                {"id":"jobs", "label":"Jobs", "unit":"job", "included":{"units":100}, "price":{
                    "kind":"tiered","mode":"graduated","tiers":[{"up_to":200,"rate":"0.02"},{"rate":"0.03"}]
                }}
            ]
        },
        "billing":{"fixed_fees":"advance"},
        "overrides":[
            {"kind":"discount","charge":"base","bps":5000,"until":"2027-01-16"},
            {"kind":"amount","charge":"base","amount":12000,"from":"2027-01-01"}
        ],
        "credits":{"charge":"jobs","grant":50,"price":400},
        "commit":{"years":[1010]}
    })).unwrap()
}

fn months(values: &[(i64, i64)]) -> Vec<Month> {
    let origin = date("2026-09-01");
    (0..)
        .zip(values)
        .map(|(index, &(usage, cost_cents))| {
            let from = origin.checked_add_months(Months::new(index)).unwrap();
            Month {
                from,
                to: from.checked_add_months(Months::new(1)).unwrap(),
                usage: BTreeMap::from([(("jobs".into(), String::new()), usage)]),
                cost_micros: Some(cost_cents * 10_000),
                cost_estimated: false,
                invoice_ids: vec![format!("inv_{index}")],
            }
        })
        .collect()
}

#[test]
fn the_approved_ramp_discount_credits_tiers_and_commit_price_to_the_cent() {
    let c = contract();
    let history = months(&[(100, 9_000), (200, 9_000), (300, 9_000)]);
    let input = Input {
        as_of: date("2026-12-01"),
        customer_id: "cus_amber",
        contract: &c,
        months: &history,
        target_bps: 5_000,
    };
    let projected = forecast(&input).unwrap();
    assert_eq!(
        (projected.from, projected.to),
        (date("2027-01-01"), date("2027-02-01"))
    );
    // $29.03 plus $61.94 in prorated fees, $4 for the credit pack.
    // 400 jobs less 100 included and 50 prepaid leaves 200 at 2c and 50 at 3c.
    assert_eq!(
        projected.bill_cents,
        Range {
            low: 10_047,
            mid: 10_047,
            high: 10_047
        }
    );
    assert_eq!(
        projected.cost_cents,
        Some(Range {
            low: 9_000,
            mid: 9_000,
            high: 9_000
        })
    );
    assert_eq!(projected.overage.as_ref().unwrap().cents.mid, 550);
    let commit = projected.commit.as_ref().unwrap();
    assert_eq!((commit.spent_cents, commit.burned_bps), (400, 3960));
    assert_eq!(commit.runs_out_on, Some(date("2027-01-11")));
    let discount = projected
        .reasons
        .iter()
        .find(|r| r.kind == ReasonKind::DiscountEnd)
        .unwrap();
    assert_eq!(discount.evidence[0].amount_cents, Some(3_097));
    assert!(
        projected
            .reasons
            .iter()
            .any(|r| r.kind == ReasonKind::Ramp && r.message.contains("2027-01-01"))
    );
    assert!(
        projected
            .reasons
            .iter()
            .any(|r| r.kind == ReasonKind::Tier && r.message.contains("tier 2 above 200"))
    );
    let finding = projected.finding.as_ref().unwrap();
    assert_eq!(
        (finding.impact_basis, finding.monthly_cents),
        (ImpactBasis::MarginShortfall, -3_977)
    );
    assert!(finding.evidence.iter().any(|e| e.id == "inv_2"));
    assert_eq!(forecast(&input).unwrap(), projected);
}

#[test]
fn a_high_usage_volume_discount_can_reduce_the_bill_but_the_money_range_stays_ordered() {
    let mut c = contract();
    c.list.charges.remove(0);
    c.overrides.clear();
    c.credits = None;
    c.commit = None;
    let ch = &mut c.list.charges[0];
    ch.included = None;
    ch.price = serde_json::from_value(json!({
        "kind":"tiered","mode":"volume","tiers":[{"up_to":100,"rate":"0.10"},{"rate":"0.01"}]
    }))
    .unwrap();
    let history = months(&[(100, 200)]);
    let input = Input {
        as_of: date("2026-10-01"),
        customer_id: "cus_amber",
        contract: &c,
        months: &history,
        target_bps: 5_000,
    };
    let forecast = forecast(&input).unwrap();
    assert_eq!(
        forecast.usage[0].units,
        Range {
            low: 50,
            mid: 100,
            high: 150
        }
    );
    assert_eq!(
        forecast.bill_cents,
        Range {
            low: 150,
            mid: 1_000,
            high: 1_000
        }
    );
    assert_eq!(
        forecast.cost_cents,
        Some(Range {
            low: 100,
            mid: 200,
            high: 300
        })
    );
    assert_eq!(forecast.confidence, Confidence::Low);
    assert!(
        forecast
            .reasons
            .iter()
            .any(|reason| reason.kind == ReasonKind::SparseHistory)
    );
}

#[test]
fn missing_cost_is_unknown_and_a_commit_without_its_year_of_usage_has_no_date() {
    let mut c = contract();
    c.start = date("2026-06-01");
    let mut history = months(&[(100, 0), (200, 0), (300, 0)]);
    for window in &mut history {
        window.cost_micros = None;
    }
    let input = Input {
        as_of: date("2026-12-01"),
        customer_id: "cus_amber",
        contract: &c,
        months: &history,
        target_bps: 5_000,
    };
    let forecast = forecast(&input).unwrap();
    assert!(forecast.cost_cents.is_none());
    assert!(forecast.commit.is_none());
    assert!(
        forecast
            .reasons
            .iter()
            .any(|r| r.message.contains("burn-down date is unknown"))
    );
    assert_eq!(
        forecast.finding.unwrap().impact_basis,
        ImpactBasis::CustomerOverage
    );
}

proptest! {
    #[test]
    fn bills_and_costs_are_ordered_and_sufficient_flat_history_stays_flat(
        usage in prop::collection::vec(150_i64..100_000, 3..=6),
        cost in 100_i64..20_000,
        flat in proptest::bool::ANY,
    ) {
        let mut c = contract();
        c.overrides.clear();
        c.commit = None;
        let values: Vec<_> = usage.iter().map(|&q| (if flat { usage[0] } else { q }, cost)).collect();
        let history = months(&values);
        let as_of = history.last().unwrap().to;
        let input = Input { as_of, customer_id: "cus_amber", contract: &c, months: &history, target_bps: 5_000 };
        let f = forecast(&input).unwrap();
        let cost_range = f.cost_cents.unwrap();
        for range in [&f.bill_cents, &f.usage[0].units, &cost_range] {
            prop_assert!(range.low <= range.mid && range.mid <= range.high);
        }
        prop_assert_eq!(cost_range, Range { low: cost, mid: cost, high: cost });
        if flat {
            prop_assert_eq!(&f.usage[0].units, &Range { low: usage[0], mid: usage[0], high: usage[0] });
            prop_assert_eq!(f.bill_cents.low, f.bill_cents.high);
        }
    }
}

#[test]
fn annual_allowances_with_missing_earlier_usage_never_look_like_overage() {
    let mut c = contract();
    c.start = date("2026-06-01");
    c.list.charges[1].included.as_mut().unwrap().per = pricelab_pricing::AllowancePer::Year;
    c.list.charges[1].included.as_mut().unwrap().units = Qty::try_units(600).unwrap();
    let history = months(&[(100, 100), (200, 100), (300, 100)]);
    let input = Input {
        as_of: date("2026-12-01"),
        customer_id: "cus_amber",
        contract: &c,
        months: &history,
        target_bps: 5_000,
    };
    assert!(matches!(
        forecast(&input),
        Err(pricelab_pricing::forecast::Error::HistoryCoverage)
    ));
}

#[test]
fn hitting_a_commit_alone_surfaces_a_date_without_counting_a_new_charge() {
    let mut c = contract();
    c.overrides.clear();
    c.credits = None;
    c.list.charges[1].included = None;
    c.commit.as_mut().unwrap().years = vec![2_000];
    let history = months(&[(100, 100), (200, 100), (300, 100)]);
    let f = forecast(&Input {
        as_of: date("2026-12-01"),
        customer_id: "cus_amber",
        contract: &c,
        months: &history,
        target_bps: 5_000,
    })
    .unwrap();
    // Historic usage charges are 200 + 400 + 700 cents. The next modeled
    // month adds 1,000 cents, reaching the commit after 22 of 31 days.
    assert_eq!(f.commit.unwrap().runs_out_on, Some(date("2026-12-22")));
    let finding = f.finding.unwrap();
    assert_eq!(finding.impact_basis, ImpactBasis::CommitBurnDown);
    assert_eq!(finding.monthly_cents, 0);
}
