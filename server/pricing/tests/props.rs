//! properties of the pricing math that must hold for any numbers, not just the fixtures.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pricelab_pricing::fixtures::{day, usage};
use pricelab_pricing::{
    Charge, OverTime, Plan, Price, Qty, Rate, Rounding, Source, TenantAggregation, Tier, TierMode,
    UnitDef, UnitRounding, Usage, price_window,
};
use proptest::prelude::*;

fn plan(source: Source, price: Price) -> Plan {
    Plan {
        id: "p".into(),
        name: "p".into(),
        currency: "usd".into(),
        units: vec![UnitDef {
            id: "u".into(),
            name: "unit".into(),
            source,
            over_time: OverTime::Sum,
            about: String::new(),
        }],
        charges: vec![Charge {
            currency: None,
            id: "c".into(),
            label: "c".into(),
            unit: Some("u".into()),
            price,
            included: None,
            cap: None,
            per_tenant: false,
        }],
    }
}

fn bill(p: &Plan, u: &[Usage]) -> i64 {
    price_window(p, u, day(2026, 1, 1), day(2026, 2, 1), Rounding::HalfUp)
        .unwrap()
        .total
}

fn meter() -> Source {
    Source::Meter { meter: "m".into() }
}

fn tiers() -> impl Strategy<Value = Vec<Tier>> {
    (
        prop::collection::vec((1_i64..50_000, 0_i64..5_000_000), 1..4),
        0_i64..5_000_000,
    )
        .prop_map(|(steps, top)| {
            let mut edge = 0;
            let mut t: Vec<Tier> = steps
                .into_iter()
                .map(|(w, r)| {
                    edge += w;
                    Tier {
                        up_to: Some(Qty::units(edge)),
                        rate: Rate(r),
                        flat: 0,
                    }
                })
                .collect();
            t.push(Tier {
                up_to: None,
                rate: Rate(top),
                flat: 0,
            });
            t
        })
}

proptest! {
    // a derived unit billed on exact units is raw x rate / per, rounded once: worked out here without the engine
    #[test]
    fn exact_derived_units_bill_raw_times_rate_over_per(raw in 0_i64..2_000_000_000, per in 1_i64..100_000, rate in 0_i64..10_000_000_000) {
        let p = plan(Source::Derived { meter: "m".into(), per, rounding: UnitRounding::Exact, tenants: TenantAggregation::RollUp, decimals: 6 }, Price::PerUnit { rate: Rate(rate) });
        let got = bill(&p, &[usage(day(2026, 1, 5), "m", "", raw)]);
        // units to a millionth, half up; then cents, half up
        let units = (i128::from(raw) * 1_000_000 * 2 + i128::from(per)) / (2 * i128::from(per));
        let want = (units * i128::from(rate) * 2 + 1_000_000_000_000) / 2_000_000_000_000;
        prop_assert_eq!(i128::from(got), want);
    }

    // splitting a month's usage over more records never changes the bill
    #[test]
    fn splitting_usage_across_days_does_not_change_the_bill(parts in prop::collection::vec(0_i64..1_000_000, 1..20), tiers in tiers()) {
        let p = plan(meter(), Price::Tiered { mode: TierMode::Graduated, tiers, select_by: None });
        let total: i64 = parts.iter().sum();
        let one = bill(&p, &[usage(day(2026, 1, 3), "m", "", total)]);
        let many: Vec<Usage> = parts.iter().enumerate().map(|(i, q)| usage(day(2026, 1, 1 + u32::try_from(i).unwrap()), "m", "", *q)).collect();
        prop_assert_eq!(one, bill(&p, &many));
    }

    // graduated tiers never bill less for more units
    #[test]
    fn graduated_tiers_never_bill_less_for_more(q in 0_i64..200_000, extra in 0_i64..50_000, tiers in tiers()) {
        let p = plan(meter(), Price::Tiered { mode: TierMode::Graduated, tiers, select_by: None });
        let a = bill(&p, &[usage(day(2026, 1, 3), "m", "", q)]);
        let b = bill(&p, &[usage(day(2026, 1, 3), "m", "", q + extra)]);
        prop_assert!(b >= a);
    }

    // volume tiers bill every unit at one tier's rate, so the bill is units x some tier rate
    #[test]
    fn volume_tiers_bill_every_unit_at_one_rate(q in 1_i64..200_000, tiers in tiers()) {
        let p = plan(meter(), Price::Tiered { mode: TierMode::Volume, tiers: tiers.clone(), select_by: None });
        let got = i128::from(bill(&p, &[usage(day(2026, 1, 3), "m", "", q)]));
        let candidates: Vec<i128> = tiers.iter().map(|t| (i128::from(q) * i128::from(t.rate.0) * 2 + 1_000_000) / 2_000_000).collect();
        prop_assert!(candidates.contains(&got), "{} not in {:?}", got, candidates);
    }

    // a discount never raises a price, and 0% changes nothing
    #[test]
    fn a_discount_never_raises_the_bill(q in 0_i64..1_000_000, rate in 0_i64..1_000_000_000, bps in 0_u32..=10_000) {
        let full = plan(meter(), Price::PerUnit { rate: Rate(rate) });
        let off = plan(meter(), Price::PerUnit { rate: Rate(rate) }.less_bps(bps));
        let u = [usage(day(2026, 1, 3), "m", "", q)];
        prop_assert!(bill(&off, &u) <= bill(&full, &u));
        prop_assert_eq!(bill(&plan(meter(), Price::PerUnit { rate: Rate(rate) }.less_bps(0)), &u), bill(&full, &u));
    }

    // an allowance takes exactly its units off the top of a per unit price
    #[test]
    fn an_allowance_bills_only_the_units_past_it(q in 0_i64..1_000_000, free in 0_i64..1_000_000, rate in 0_i64..1_000_000_000) {
        let mut p = plan(meter(), Price::PerUnit { rate: Rate(rate) });
        p.charges[0].included = Some(pricelab_pricing::Allowance { units: Qty::units(free), per: pricelab_pricing::AllowancePer::Period, times: None });
        let with = bill(&p, &[usage(day(2026, 1, 3), "m", "", q)]);
        let without = bill(&plan(meter(), Price::PerUnit { rate: Rate(rate) }), &[usage(day(2026, 1, 3), "m", "", (q - free).max(0))]);
        prop_assert_eq!(with, without);
    }

    // json in, json out: any per unit rate survives a round trip as text
    #[test]
    fn rates_and_quantities_survive_json(rate in any::<i64>(), q in any::<i64>()) {
        let r: Rate = serde_json::from_str(&serde_json::to_string(&Rate(rate)).unwrap()).unwrap();
        let back: Qty = serde_json::from_str(&serde_json::to_string(&Qty(q)).unwrap()).unwrap();
        prop_assert_eq!((r, back), (Rate(rate), Qty(q)));
    }
}

fn discounted(rate: i64, bps: u32) -> pricelab_pricing::Contract {
    let mut c = pricelab_pricing::fixtures::volume_tiers();
    c.list.charges[0].price = Price::PerUnit { rate: Rate(rate) };
    c.overrides = vec![pricelab_pricing::Override::Discount {
        charge: None,
        bps,
        window: pricelab_pricing::Window::default(),
    }];
    c
}

proptest! {
    // review E4: a discount is taken off the exact line amount and rounded once, also on tiny per-token rates
    #[test]
    fn a_discount_on_a_small_rate_is_exact_line_math_rounded_once(rate in 1_i64..=100, bps in 0_u32..=10_000, q in 0_i64..5_000_000_000) {
        let s = pricelab_pricing::statement(&discounted(rate, bps), &[usage(day(2026, 1, 10), "calls", "", q)], day(2026, 2, 1)).unwrap();
        // q units x rate millionths of a cent x (10000 - bps) / 10000, in cents, half up
        let n = i128::from(q) * i128::from(rate) * i128::from(10_000 - bps);
        let d = 1_000_000_i128 * 10_000;
        prop_assert_eq!(i128::from(s.total), (2 * n + d) / (2 * d));
    }

    // review E6: any i64 rate, amount or quantity gives a bill or an error, never a panic or a wrapped number
    #[test]
    fn any_i64_input_is_a_bill_or_an_error_never_a_panic(rate in any::<i64>(), amount in any::<i64>(), q1 in any::<i64>(), q2 in any::<i64>(), bps in 0_u32..=10_000) {
        let mut c = discounted(rate, bps);
        c.list.charges.push(Charge { currency: None, id: "fee".into(), label: "fee".into(), unit: None, price: Price::Flat { amount }, included: None, cap: None, per_tenant: false });
        let u = [usage(day(2026, 1, 10), "calls", "", q1), usage(day(2026, 1, 11), "calls", "", q2)];
        if let Ok(s) = pricelab_pricing::statement(&c, &u, day(2026, 3, 1)) {
            // when it bills, the total is the exact sum of its lines
            let sum: i128 = s.invoices.iter().flat_map(|i| &i.lines).map(|l| i128::from(l.amount)).sum();
            prop_assert_eq!(i128::from(s.total), sum);
        }
    }
}

/// the exact reference for a discounted line, in decimal digits (most significant first), a
/// different method from the engine's: `q` units x `rate` millionths of a cent x each
/// `(10000 - bps)`, then the cent sits `12 + 4 x discounts` digits from the right, rounded half up
fn reference_cents(q: i64, rate: i64, bps: &[u32]) -> i128 {
    let mut digits: Vec<u8> = vec![0];
    let times = |digits: &mut Vec<u8>, m: u64| {
        let mut carry: u128 = 0;
        for d in digits.iter_mut().rev() {
            let v = u128::from(*d) * u128::from(m) + carry;
            *d = u8::try_from(v % 10).unwrap();
            carry = v / 10;
        }
        while carry > 0 {
            digits.insert(0, u8::try_from(carry % 10).unwrap());
            carry /= 10;
        }
    };
    digits[0] = 1;
    times(&mut digits, u64::try_from(q).unwrap());
    times(&mut digits, 1_000_000);
    times(&mut digits, u64::try_from(rate).unwrap());
    for b in bps {
        times(&mut digits, u64::from(10_000 - b));
    }
    let cut = 12 + 4 * bps.len();
    while digits.len() <= cut {
        digits.insert(0, 0);
    }
    let (whole, frac) = digits.split_at(digits.len() - cut);
    let cents = whole.iter().fold(0_i128, |a, d| a * 10 + i128::from(*d));
    cents + i128::from(frac[0] >= 5)
}

proptest! {
    // review E4, E6, E16: any stack of up to 10 discounts on any line up to $10M is the exact line
    // amount times every discount, rounded once half up: never an overflow error, a panic or a wrapped number
    #[test]
    fn any_stack_of_discounts_on_a_line_up_to_ten_million_dollars_rounds_once_exactly(
        q in 0_i64..=1_000_000,
        rate in 1_i64..=1_000_000_000,
        bps in prop::collection::vec(1_u32..=10_000, 0..=10),
    ) {
        let mut c = discounted(rate, 0);
        c.overrides = bps.iter().map(|b| pricelab_pricing::Override::Discount {
            charge: None,
            bps: *b,
            window: pricelab_pricing::Window::default(),
        }).collect();
        let s = pricelab_pricing::statement(&c, &[usage(day(2026, 1, 10), "calls", "", q)], day(2026, 2, 1)).unwrap();
        prop_assert_eq!(i128::from(s.total), reference_cents(q, rate, &bps));
    }
}
