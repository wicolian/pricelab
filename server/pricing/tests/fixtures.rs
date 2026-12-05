//! each fixture billed to the cent, with the numbers worked out by hand in the comments.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pricelab_pricing::fixtures::{self, day, usage};
use pricelab_pricing::{
    BandPricing, Invoice, LineKind, Override, Qty, Rate, Source, Statement, UnitRounding, Window,
    statement,
};

fn on(s: &Statement, y: i32, m: u32, d: u32) -> &Invoice {
    s.invoices
        .iter()
        .find(|i| i.issued_on == day(y, m, d))
        .unwrap_or_else(|| {
            panic!(
                "no invoice on {y}-{m}-{d}: {:#?}",
                s.invoices.iter().map(|i| i.issued_on).collect::<Vec<_>>()
            )
        })
}

fn totals(s: &Statement) -> Vec<i64> {
    s.invoices.iter().map(|i| i.total).collect()
}

#[test]
fn fixture_1_bills_actual_units_at_the_contract_rate_then_list_after_the_initial_term() {
    let s = statement(
        &fixtures::enterprise(),
        &fixtures::enterprise_usage(),
        day(2027, 5, 1),
    )
    .unwrap();
    // april 2026: 7,512,345 requests / 15,000 = 500.823 units x $0.81 = $405.66663 -> $405.67
    let april = on(&s, 2026, 5, 1);
    assert_eq!(april.total, 40_567);
    assert_eq!(april.lines[0].quantity, Qty::parse("500.823").unwrap());
    // 500.823 units is past the 500 band: a guide only, the price stays $0.81
    assert!(
        april.notes[0].contains("in the 2,000 units a year band"),
        "{:?}",
        april.notes
    );
    // may 2026: no usage, so $0.00, and no minimum is billed
    assert_eq!(on(&s, 2026, 6, 1).total, 0);
    // april 2027 is after the initial term: 7,500,000 / 15,000 = 500 units x $0.90 = $450.00
    assert_eq!(on(&s, 2027, 5, 1).total, 45_000);
    assert_eq!(s.invoices.len(), 13);
    assert_eq!(s.total, 40_567 + 45_000);
}

#[test]
fn fixture_1_exactly_at_a_band_edge_is_in_that_band_and_the_price_does_not_move() {
    let u = [usage(day(2026, 4, 9), "api_requests", "t01", 7_500_000)];
    let s = statement(&fixtures::enterprise(), &u, day(2026, 5, 1)).unwrap();
    // 500 units exactly: the 500 band, $405.00
    assert_eq!(s.invoices[0].total, 40_500);
    assert!(s.invoices[0].notes[0].contains("in the 500 units a year band"));
}

#[test]
fn fixture_1_keeps_four_decimals_of_a_unit_and_each_rounding_mode_is_a_contract_choice() {
    // 7,507,000 requests / 15,000 = 500.466666... units
    let u = [usage(day(2026, 4, 9), "api_requests", "t01", 7_507_000)];
    let bill = |mode: UnitRounding| {
        let mut c = fixtures::enterprise();
        if let Source::Derived { rounding, .. } = &mut c.list.units[0].source {
            *rounding = mode;
        }
        let s = statement(&c, &u, day(2026, 5, 1)).unwrap();
        (s.invoices[0].lines[0].quantity, s.invoices[0].total)
    };
    // exact, 4 decimals: 500.4667 x $0.81 = $405.378027 -> $405.38
    assert_eq!(
        bill(UnitRounding::Exact),
        (Qty::parse("500.4667").unwrap(), 40_538)
    );
    // every started unit: 501 x $0.81 = $405.81
    assert_eq!(bill(UnitRounding::Up), (Qty::units(501), 40_581));
    // whole units only: 500 x $0.81 = $405.00
    assert_eq!(bill(UnitRounding::Down), (Qty::units(500), 40_500));
    // nearest: 500.47 rounds to 500
    assert_eq!(bill(UnitRounding::Nearest), (Qty::units(500), 40_500));
}

#[test]
fn fixture_1_an_initial_term_that_ends_mid_month_splits_that_month_at_the_day() {
    let mut c = fixtures::enterprise();
    c.initial_term_end = Some(day(2027, 3, 16));
    c.overrides = vec![Override::Discount {
        charge: Some("units".into()),
        bps: 1_000,
        window: Window {
            from: None,
            until: Some(day(2027, 3, 16)),
            ..Window::default()
        },
    }];
    let u = [
        usage(day(2027, 3, 10), "api_requests", "t01", 1_500_000),
        usage(day(2027, 3, 20), "api_requests", "t02", 1_500_000),
    ];
    let s = statement(&c, &u, day(2027, 4, 1)).unwrap();
    let march = on(&s, 2027, 4, 1);
    // 100 units to 15 march at $0.81 = $81.00, 100 units after at $0.90 = $90.00
    assert_eq!(
        march.lines.iter().map(|l| l.amount).collect::<Vec<_>>(),
        vec![8_100, 9_000]
    );
    assert_eq!(march.total, 17_100);
}

#[test]
fn fixture_1_a_term_that_ends_mid_month_bills_only_usage_inside_the_term() {
    let mut c = fixtures::enterprise();
    c.end = Some(day(2026, 6, 16));
    let u = [
        usage(day(2026, 6, 10), "api_requests", "t01", 150_000),
        usage(day(2026, 6, 20), "api_requests", "t01", 150_000),
    ];
    let s = statement(&c, &u, day(2026, 7, 1)).unwrap();
    // 10 units x $0.81; the record on 20 june is after the term
    let last = s.invoices.last().unwrap();
    assert_eq!((last.issued_on, last.total), (day(2026, 6, 16), 810));
}

#[test]
fn fixture_1_priced_bands_set_the_rate_by_the_year_to_date_band() {
    let mut c = fixtures::enterprise();
    c.overrides.clear();
    let rates = ["0.90", "0.85", "0.81", "0.78", "0.75"]
        .map(|r| Rate::dollars(r).unwrap())
        .to_vec();
    c.bands.as_mut().unwrap().pricing = BandPricing::Priced {
        charge: "units".into(),
        rates,
    };
    let s = statement(&c, &fixtures::enterprise_usage(), day(2026, 5, 1)).unwrap();
    // 500.823 units is in the 2,000 band: $0.85 x 500.823 = $425.69955 -> $425.70
    assert_eq!(s.invoices[0].total, 42_570);
}

#[test]
fn fixture_1b_custom_tiers_by_active_tenants_pick_the_rate() {
    let s = statement(
        &fixtures::enterprise_tenant_tiers(),
        &fixtures::tenant_tiers_usage(),
        day(2026, 5, 1),
    )
    .unwrap();
    // 30 tenants is the 26 to 100 tier: 100 units x $0.75
    assert_eq!(s.invoices[0].total, 7_500);
    // 25 tenants with the same 1,500,000 requests: the first tier, 100 x $0.81
    let u: Vec<_> = (1..=25)
        .map(|i| {
            usage(
                day(2026, 4, 12),
                "api_requests",
                &format!("t{i:02}"),
                60_000,
            )
        })
        .collect();
    let s = statement(&fixtures::enterprise_tenant_tiers(), &u, day(2026, 5, 1)).unwrap();
    assert_eq!(s.invoices[0].total, 8_100);
}

#[test]
fn fixture_2_seats_in_advance_prorated_and_overage_in_arrears_past_the_per_seat_allowance() {
    let s = statement(
        &fixtures::seat_overage(),
        &fixtures::seat_overage_usage(),
        day(2026, 4, 1),
    )
    .unwrap();
    // 15 january: 17 of 31 days. platform $500 x 17/31 = $274.19; 10 seats x $40 x 17/31 = $219.35
    let first = on(&s, 2026, 1, 15);
    assert_eq!(
        first.lines.iter().map(|l| l.amount).collect::<Vec<_>>(),
        vec![27_419, 21_935]
    );
    // 1 february: $500 + 10 x $40 for february, and january's 12,345 tasks less 10 x 1,000 included = 2,345 x $0.02
    let feb = on(&s, 2026, 2, 1);
    assert_eq!(feb.total, 50_000 + 40_000 + 4_690);
    // 1 march: 12 seats; february's 10,000 tasks are inside 12 x 1,000, so $0.00 overage
    let mar = on(&s, 2026, 3, 1);
    assert_eq!(mar.total, 50_000 + 48_000);
    assert!(
        mar.lines
            .iter()
            .any(|l| l.kind == LineKind::Usage && l.amount == 0)
    );
}

#[test]
fn fixture_3_volume_tiers_bill_every_call_at_the_reached_tier() {
    let s = statement(
        &fixtures::volume_tiers(),
        &fixtures::volume_usage(),
        day(2026, 5, 1),
    )
    .unwrap();
    // 10,000 x $0.01 (at the edge); 10,001 x $0.008 = $80.008; 250,000 x $0.006; nothing
    assert_eq!(totals(&s), vec![10_000, 8_001, 150_000, 0]);
}

#[test]
fn fixture_3_a_cap_cuts_a_month_to_the_cap() {
    let mut c = fixtures::volume_tiers();
    c.list.charges[0].cap = Some(100_000);
    let s = statement(&c, &fixtures::volume_usage(), day(2026, 5, 1)).unwrap();
    assert_eq!(totals(&s), vec![10_000, 8_001, 100_000, 0]);
    assert_eq!(s.invoices[2].lines.last().unwrap().amount, -50_000);
}

#[test]
fn fixture_4_prepaid_credits_roll_over_one_month_and_stop_at_the_balance_cap() {
    let mut c = fixtures::prepaid_credits();
    c.end = Some(day(2026, 7, 1));
    let s = statement(&c, &fixtures::credits_usage(), day(2026, 7, 1)).unwrap();
    // a $100 pack each month in advance; march used 1,500 of 1,100 held, so 400 x $0.12 = $48.00 on 1 april
    assert_eq!(
        totals(&s),
        vec![10_000, 10_000, 10_000, 14_800, 10_000, 10_000, 0]
    );
    // may: 1,000 from april still held, so only 500 of the 1,000 grant fits under the 1,500 cap
    let may = on(&s, 2026, 6, 1).credits.clone().unwrap();
    assert_eq!(
        (may.granted, may.used, may.forfeited, may.balance),
        (
            Qty::units(500),
            Qty::units(200),
            Qty::units(500),
            Qty::units(1_300)
        )
    );
    // june: april's 800 left expire after one month of rollover
    let june = on(&s, 2026, 7, 1).credits.clone().unwrap();
    assert_eq!(
        (june.expired, june.balance),
        (Qty::units(800), Qty::units(1_500))
    );
}

#[test]
fn fixture_5_a_ramped_commit_bills_the_shortfall_at_each_year_end() {
    let s = statement(
        &fixtures::ramped_commit(),
        &fixtures::commit_usage(),
        day(2028, 7, 1),
    )
    .unwrap();
    // year 1: 12 x 15,000 x $0.05 = $9,000 of $12,000: a $3,000 true-up with june 2027
    assert_eq!(on(&s, 2027, 7, 1).total, 75_000 + 300_000);
    // year 2: 12 x 32,000 x $0.045 = $17,280 of $18,000: a $720 true-up with june 2028
    assert_eq!(on(&s, 2028, 7, 1).total, 144_000 + 72_000);
    assert_eq!(s.total, 12 * 75_000 + 300_000 + 12 * 144_000 + 72_000);
}

#[test]
fn fixture_5_a_contract_that_ends_mid_year_prorates_that_year_commit_by_days() {
    let mut c = fixtures::ramped_commit();
    c.end = Some(day(2027, 1, 16));
    let s = statement(&c, &fixtures::commit_usage(), day(2027, 2, 1)).unwrap();
    // 199 of 365 days of $12,000 = $6,542.47; spend 7 x $750 = $5,250; true-up $1,292.47
    let last = s.invoices.last().unwrap();
    assert_eq!(
        (last.issued_on, last.total),
        (day(2027, 1, 16), 75_000 + 129_247)
    );
}

#[test]
fn calendar_and_anniversary_periods_start_on_different_days() {
    let mut c = fixtures::volume_tiers();
    c.start = day(2026, 1, 31);
    c.billing.anchor = pricelab_pricing::Anchor::Anniversary;
    let s = statement(&c, &[], day(2026, 4, 1)).unwrap();
    // 31 jan, 28 feb (clamped), 31 mar: each period counts from the start day
    assert_eq!(
        s.invoices.iter().map(|i| i.issued_on).collect::<Vec<_>>(),
        vec![day(2026, 2, 28), day(2026, 3, 31)]
    );
}

#[test]
fn a_bad_contract_is_an_error_not_a_panic() {
    let mut c = fixtures::enterprise();
    c.billing.every_months = 2;
    assert!(statement(&c, &[], day(2026, 5, 1)).is_err());
    let mut c = fixtures::enterprise();
    c.overrides = vec![Override::Rate {
        charge: "missing".into(),
        rate: Rate(1),
        window: Window::default(),
    }];
    assert!(statement(&c, &[], day(2026, 5, 1)).is_err());
    let bad: Result<pricelab_pricing::Contract, _> = serde_json::from_str(r#"{"id":"x"}"#);
    assert!(bad.is_err());
}

#[test]
fn explain_puts_the_contract_and_the_customer_numbers_in_plain_words() {
    let words = pricelab_pricing::explain(
        &fixtures::enterprise(),
        &fixtures::enterprise_usage(),
        day(2026, 5, 1),
    )
    .unwrap()
    .join("\n");
    for want in [
        "1 unit = 15,000 api requests (about 750 dashboard views)",
        "$0.81 each, which is 10% off the $0.90 each list price, until 2027-03-31",
        "After that the list price applies",
        "Billed monthly on calendar periods (from the 1st), in arrears",
        "No minimum",
        "not a minimum commitment",
        "500.823 units at $0.81 each = $405.67",
        "embeds the product for 3 tenants",
    ] {
        assert!(words.contains(want), "missing {want:?} in:\n{words}");
    }
}

#[test]
fn stripe_mapping_says_which_blocks_stripe_prices_and_which_pricelab_computes() {
    use pricelab_pricing::{PricedBy, map, priced_by};
    // a plain volume price book: Stripe prices it
    assert_eq!(priced_by(&map(&fixtures::volume_tiers())), PricedBy::Stripe);
    // four decimals of a derived unit, a commit, credits, tenant tiers: pricelab computes them
    for c in [
        fixtures::enterprise(),
        fixtures::ramped_commit(),
        fixtures::prepaid_credits(),
        fixtures::enterprise_tenant_tiers(),
    ] {
        assert_eq!(priced_by(&map(&c)), PricedBy::Engine, "{}", c.id);
    }
    let words = map(&fixtures::enterprise())
        .into_iter()
        .map(|m| m.stripe)
        .collect::<Vec<_>>()
        .join("; ");
    assert!(words.contains("coupon with duration"), "{words}");
}

#[test]
fn fixture_3_a_monthly_minimum_tops_up_a_short_month_and_is_prorated_when_the_term_ends_mid_month()
{
    let mut c = fixtures::volume_tiers();
    c.minimum = Some(pricelab_pricing::Minimum {
        currency: None,
        per_period: 15_000,
        counts: pricelab_pricing::Counts::Usage,
    });
    let s = statement(&c, &fixtures::volume_usage(), day(2026, 5, 1)).unwrap();
    // $100.00 + $50.00 top-up; $80.01 + $69.99; $1,500.00 is past the minimum; no usage = $150.00
    assert_eq!(totals(&s), vec![15_000, 15_000, 150_000, 15_000]);
    assert_eq!(s.invoices[1].lines.last().unwrap().kind, LineKind::Minimum);
    // the term ends on 16 april: 15 of 30 days of $150.00 = $75.00
    c.end = Some(day(2026, 4, 16));
    let s = statement(&c, &fixtures::volume_usage(), day(2026, 5, 1)).unwrap();
    assert_eq!(s.invoices.last().unwrap().total, 7_500);
    let words = pricelab_pricing::contract_words(&c).join(" ");
    assert!(
        words.contains("Minimum: at least $150.00 of usage each billing period")
            && !words.contains("No minimum"),
        "{words}"
    );
}

// review fixes (E2, E3, E4, E6, E7, E8): each test fails on e3e0522

#[test]
fn fixture_2_advance_billing_through_a_period_end_bills_that_period_usage_on_its_end_day() {
    let mut u = fixtures::seat_overage_usage();
    u.push(usage(day(2026, 3, 10), "tasks", "", 14_000));
    // through 1 april, the contract runs on: march's 14,000 tasks less 12 seats x 1,000 = 2,000 x $0.02 = $40.00
    let s = statement(&fixtures::seat_overage(), &u, day(2026, 4, 1)).unwrap();
    assert_eq!(on(&s, 2026, 4, 1).total, 4_000);
    // a month later the same march overage sits on the 1 april invoice next to april's fees
    let s = statement(&fixtures::seat_overage(), &u, day(2026, 5, 1)).unwrap();
    assert_eq!(on(&s, 2026, 4, 1).total, 50_000 + 48_000 + 4_000);
}

#[test]
fn arrears_seats_carry_the_last_count_into_a_month_and_a_part_with_no_new_record() {
    let mut c = fixtures::seat_overage();
    c.billing.fixed_fees = pricelab_pricing::Timing::Arrears;
    c.overrides = vec![Override::Discount {
        charge: None,
        bps: 1_000,
        window: Window {
            from: None,
            until: Some(day(2026, 2, 16)),
            ..Window::default()
        },
    }];
    // 10 seats on 15 january, never recorded again
    let u = vec![
        usage(day(2026, 1, 15), "seats", "", 10),
        usage(day(2026, 2, 15), "tasks", "", 15_000),
    ];
    let s = statement(&c, &u, day(2026, 4, 1)).unwrap();
    // february, split on the 16th: platform $450 x 15/28 = $241.07 and $500 x 13/28 = $232.14;
    // 10 seats at $36 x 15/28 = $192.86 and at $40 x 13/28 = $185.71;
    // 15,000 tasks less 10 x 1,000 included = 5,000 x $0.018 = $90.00
    let feb = on(&s, 2026, 3, 1);
    assert_eq!(
        feb.lines.iter().map(|l| l.amount).collect::<Vec<_>>(),
        vec![24_107, 23_214, 19_286, 18_571, 9_000]
    );
    assert_eq!(feb.total, 94_178);
    // march: no record at all, still 10 seats: $500 + $400 and no tasks
    assert_eq!(on(&s, 2026, 4, 1).total, 90_000);
}

#[test]
fn a_discount_on_a_small_per_token_rate_is_taken_off_the_line_not_the_rate() {
    let mut c = fixtures::volume_tiers();
    // $0.15 per 1M tokens is 15 millionths of a cent a token
    c.list.charges[0].price = pricelab_pricing::Price::PerUnit { rate: Rate(15) };
    c.overrides = vec![Override::Discount {
        charge: None,
        bps: 1_500,
        window: Window::default(),
    }];
    let u = [usage(day(2026, 1, 10), "calls", "", 1_000_000_000)];
    let s = statement(&c, &u, day(2026, 2, 1)).unwrap();
    // 1,000,000,000 tokens x $0.15 / 1M = $150.00, less 15% = $127.50 (not $130.00 from a rounded rate)
    assert_eq!(s.total, 12_750);
}

#[test]
fn usage_too_large_to_count_is_an_overflow_error_not_a_saturated_bill() {
    let c = fixtures::volume_tiers();
    // 10^13 calls is 10^19 millionths of a call: past an i64
    let one = [usage(day(2026, 1, 10), "calls", "", 10_000_000_000_000)];
    assert_eq!(
        statement(&c, &one, day(2026, 2, 1)),
        Err(pricelab_pricing::Error::Overflow)
    );
    // two records whose sum is past an i64
    let two = [
        usage(day(2026, 1, 10), "calls", "", 6_000_000_000_000_000_000),
        usage(day(2026, 1, 11), "calls", "", 6_000_000_000_000_000_000),
    ];
    assert_eq!(
        statement(&c, &two, day(2026, 2, 1)),
        Err(pricelab_pricing::Error::Overflow)
    );
}

#[test]
fn negative_rates_amounts_caps_and_usage_are_refused() {
    let to = day(2026, 3, 1);
    let mut c = fixtures::enterprise();
    c.overrides = vec![Override::Rate {
        charge: "units".into(),
        rate: Rate(-1),
        window: Window::default(),
    }];
    assert!(matches!(
        statement(&c, &[], to),
        Err(pricelab_pricing::Error::Invalid(_))
    ));
    let mut c = fixtures::seat_overage();
    c.overrides = vec![Override::Amount {
        charge: "platform".into(),
        amount: -100,
        window: Window::default(),
    }];
    assert!(matches!(
        statement(&c, &[], to),
        Err(pricelab_pricing::Error::Invalid(_))
    ));
    let mut c = fixtures::volume_tiers();
    c.list.charges[0].cap = Some(-1);
    assert!(matches!(
        statement(&c, &[], to),
        Err(pricelab_pricing::Error::Invalid(_))
    ));
    let neg = [usage(day(2026, 1, 10), "calls", "", -5)];
    assert!(matches!(
        statement(&fixtures::volume_tiers(), &neg, to),
        Err(pricelab_pricing::Error::Invalid(_))
    ));
}

#[test]
fn stacked_one_basis_point_discounts_on_a_one_cent_line_round_once_to_one_cent() {
    let stack = |bps: &[u32]| {
        let mut c = fixtures::volume_tiers();
        c.list.charges[0].price = pricelab_pricing::Price::PerUnit {
            rate: Rate::cents(1),
        };
        c.overrides = bps
            .iter()
            .map(|b| Override::Discount {
                charge: None,
                bps: *b,
                window: Window::default(),
            })
            .collect();
        c
    };
    let u = [usage(day(2026, 1, 10), "calls", "", 1)];
    // review E4: one cent x 0.9999^7 = 0.9993 cents, rounds to 1 cent (not an overflow error)
    let s = statement(&stack(&[1; 7]), &u, day(2026, 2, 1)).unwrap();
    assert_eq!(s.total, 1);
    // review E16: one cent x 0.9999^6 x 0.99 = 0.9894 cents, rounds to 1 cent (not a panic or 0)
    let s = statement(&stack(&[1, 1, 1, 1, 1, 1, 100]), &u, day(2026, 2, 1)).unwrap();
    assert_eq!(s.total, 1);
}

#[test]
fn a_gauge_that_falls_across_a_split_takes_the_allowance_off_its_final_count() {
    let mut c = fixtures::volume_tiers();
    c.list.units[0].over_time = pricelab_pricing::OverTime::Last;
    c.list.charges[0].price = pricelab_pricing::Price::PerUnit {
        rate: Rate::cents(1),
    };
    c.list.charges[0].included = Some(pricelab_pricing::Allowance {
        units: Qty::units(10),
        per: pricelab_pricing::AllowancePer::Period,
        times: None,
    });
    // the same rate until 16 january: only there to split january in two parts
    c.overrides = vec![Override::Rate {
        charge: "api".into(),
        rate: Rate::cents(1),
        window: Window {
            from: None,
            until: Some(day(2026, 1, 16)),
            ..Window::default()
        },
    }];
    // the gauge reads 10 on the 10th and 5 on the 20th: january ends at 5, all inside the 10 included
    let u = [
        usage(day(2026, 1, 10), "calls", "", 10),
        usage(day(2026, 1, 20), "calls", "", 5),
    ];
    let s = statement(&c, &u, day(2026, 2, 1)).unwrap();
    // review E8: no line below zero, and $0.00 for january
    let jan = on(&s, 2026, 2, 1);
    assert!(jan.lines.iter().all(|l| l.amount >= 0), "{:#?}", jan.lines);
    assert_eq!(jan.total, 0);
}

#[test]
fn fixture_6_a_gauge_bills_one_count_at_one_price_when_the_price_changes_mid_month() {
    let s = statement(
        &fixtures::gauges(),
        &fixtures::gauges_usage(),
        day(2026, 3, 1),
    )
    .unwrap();
    let amounts = |i: &Invoice| {
        i.lines
            .iter()
            .map(|l| (l.charge.clone(), l.amount))
            .collect::<Vec<_>>()
    };
    // january rises 4 -> 9, $2.00 until the 16th, $3.00 after.
    // last: 9 at month end, less 5 included = 4 at the month-end price $3.00 = $12.00
    // max: 9, reached on the 25th, in the $3.00 part = $27.00
    let jan = on(&s, 2026, 2, 1);
    assert_eq!(
        amounts(jan),
        vec![("running".into(), 1_200), ("peak".into(), 2_700)]
    );
    // february falls 12 -> 6, $3.00 until the 16th, $2.00 after.
    // last: 6 at month end, less 5 included = 1 at the month-end price $2.00 = $2.00
    // max: 12, reached on the 3rd, in the $3.00 part = $36.00
    let feb = on(&s, 2026, 3, 1);
    assert_eq!(
        amounts(feb),
        vec![("running".into(), 200), ("peak".into(), 3_600)]
    );
    assert_eq!(totals(&s), vec![3_900, 3_800]);
}

fn amounts(i: &Invoice) -> Vec<i64> {
    i.lines.iter().map(|l| l.amount).collect()
}

#[test]
fn a_last_gauge_with_create_prorations_bills_each_price_segment_its_own_last_value() {
    let [(c, u, to), ..] = &fixtures::stripe_gauge_cases()[..] else {
        panic!("three cases")
    };
    let s = statement(c, u, *to).unwrap();
    // stripe sandbox, flexible billing, create_prorations: 10 and 7 before the swap on the
    // 16th, 3 after. the segment before bills its last value 7 at $1.00 = $7.00, the segment
    // after its last value 3 at $5.00 = $15.00: $22.00 (rule 9 without a proration: 3 x $5 = $15)
    let jan = on(&s, 2026, 2, 1);
    assert_eq!(amounts(jan), vec![700, 1_500]);
    assert_eq!(totals(&s), vec![2_200]);
}

#[test]
fn a_last_gauge_with_proration_none_bills_only_after_the_change_and_carries_nothing() {
    let cases = fixtures::stripe_gauge_cases();
    let (c, u, to) = &cases[1];
    let s = statement(c, u, *to).unwrap();
    // stripe sandbox, none: the 7 before the swap is not charged, 3 after at $5.00 = $15.00
    assert_eq!(on(&s, 2026, 2, 1).total, 1_500);
    // february: 4 on the 5th at $5.00, the price goes back to $1.00 on the 16th and nothing
    // is reported after it: only the segment after the change bills, and it has no value, so
    // $0.00 (rule 9 without a proration carries the 4 to the month end: 4 x $1 = $4.00)
    assert_eq!(on(&s, 2026, 3, 1).total, 0);
    assert_eq!(s.total, 1_500);
}

#[test]
fn a_last_gauge_with_no_value_after_the_swap_bills_zero_for_the_new_segment() {
    let cases = fixtures::stripe_gauge_cases();
    let (c, u, to) = &cases[2];
    let s = statement(c, u, *to).unwrap();
    // stripe sandbox, create_prorations, nothing reported after the swap: 7 at $1.00 = $7.00
    // and 0 at $5.00 (rule 9 without a proration bills the final 7 at $5.00 = $35.00)
    assert_eq!(on(&s, 2026, 2, 1).total, 700);
}

#[test]
fn proration_none_drops_counter_usage_before_the_price_change() {
    let mut c = fixtures::volume_tiers();
    c.list.charges[0].price = pricelab_pricing::Price::PerUnit {
        rate: Rate::cents(1),
    };
    c.overrides = vec![Override::Rate {
        charge: "api".into(),
        rate: Rate::cents(2),
        window: Window {
            from: Some(day(2026, 1, 16)),
            until: None,
            ..Window::default()
        },
    }];
    let u = [
        usage(day(2026, 1, 10), "calls", "", 100),
        usage(day(2026, 1, 20), "calls", "", 50),
    ];
    // the default bills each part at its own price: 100 x $0.01 + 50 x $0.02 = $2.00
    assert_eq!(statement(&c, &u, day(2026, 2, 1)).unwrap().total, 200);
    // stripe `none`: "the pre-swap amount isn't charged", so only 50 x $0.02 = $1.00
    c.billing.proration = Some(pricelab_pricing::Proration::NewPriceOnly);
    assert_eq!(statement(&c, &u, day(2026, 2, 1)).unwrap().total, 100);
}

#[test]
fn a_stripe_price_change_maps_to_its_proration() {
    use pricelab_pricing::Proration::{CreateProrations, NewPriceOnly};
    let p = pricelab_pricing::Proration::from_stripe;
    // stripe's default behaviour is create_prorations, and flexible is the default mode
    assert_eq!(p(None, None), CreateProrations);
    assert_eq!(
        p(Some("always_invoice"), Some("flexible")),
        CreateProrations
    );
    assert_eq!(p(Some("none"), Some("flexible")), NewPriceOnly);
    // classic billing ignores pre-swap usage whatever the behaviour
    assert_eq!(p(Some("create_prorations"), Some("classic")), NewPriceOnly);
}

#[test]
fn events_on_the_swap_day_go_to_the_price_segment_their_time_falls_in() {
    let cases = fixtures::stripe_gauge_cases();
    let total = |i: usize| {
        let (c, u, to) = &cases[i];
        statement(c, u, *to).unwrap().total
    };
    // the stripe sandbox run, all on one day: 10 at 10:00 and 7 at 10:05, swap $1 -> $5 at
    // 10:10, 3 at 10:15. create_prorations: 7 x $1.00 + 3 x $5.00 = $22.00
    assert_eq!(total(3), 2_200);
    // none: only the 3 after the swap, at $5.00 = $15.00
    assert_eq!(total(4), 1_500);
    // nothing reported after the swap. create_prorations: 7 x $1.00 + 0 = $7.00
    assert_eq!(total(5), 700);
    // none: the segment after the swap has no value, so $0.00
    assert_eq!(total(6), 0);
}

#[test]
fn an_untimed_record_on_the_day_of_a_timed_price_change_is_refused() {
    let cases = fixtures::stripe_gauge_cases();
    let (c, _, to) = &cases[3];
    // a record with only a date on the swap day could be before or after the 10:10 swap
    let u = [usage(day(2026, 1, 5), "agents", "", 7)];
    let err = statement(c, &u, *to).unwrap_err().to_string();
    assert!(err.contains("has no time"), "{err}");
}

#[test]
fn two_stripe_prices_with_equal_terms_are_two_price_segments() {
    let [(c, u, to), ..] = &fixtures::stripe_gauge_cases()[..] else {
        panic!("cases")
    };
    let mut c = c.clone();
    // the swap on the 16th goes to a second Price at the same $1.00
    for o in &mut c.overrides {
        if let Override::Rate { rate, .. } = o {
            *rate = Rate::dollars("1.00").unwrap();
        }
    }
    // create_prorations: the old Price's segment bills its last value 7 at $1.00, the new
    // Price's segment its last value 3 at $1.00: $10.00
    assert_eq!(statement(&c, u, *to).unwrap().total, 1_000);
}

#[test]
fn a_discount_only_change_under_proration_none_keeps_the_usage_before_it() {
    let mut c = fixtures::volume_tiers();
    c.list.charges[0].price = pricelab_pricing::Price::PerUnit {
        rate: Rate::cents(1),
    };
    // a 50% coupon from the 16th: the same Stripe Price, so no price change
    c.overrides = vec![Override::Discount {
        charge: Some("api".into()),
        bps: 5_000,
        window: Window {
            from: Some(day(2026, 1, 16)),
            ..Window::default()
        },
    }];
    c.billing.proration = Some(pricelab_pricing::Proration::NewPriceOnly);
    let u = [
        usage(day(2026, 1, 10), "calls", "", 100),
        usage(day(2026, 1, 20), "calls", "", 50),
    ];
    // nothing is dropped: 100 x $0.01 + 50 x $0.005 = $1.25
    assert_eq!(statement(&c, &u, day(2026, 2, 1)).unwrap().total, 125);
}

#[test]
fn proration_none_aggregates_the_new_price_from_the_swap_before_rounding_units() {
    let mut c = fixtures::volume_tiers();
    // a sum meter, 10 calls make one unit, every started unit counts
    c.list.units[0].source = Source::Derived {
        meter: "calls".into(),
        per: 10,
        rounding: UnitRounding::Up,
        tenants: pricelab_pricing::TenantAggregation::RollUp,
        decimals: 6,
    };
    c.list.charges[0].price = pricelab_pricing::Price::PerUnit {
        rate: Rate::dollars("1.00").unwrap(),
    };
    c.overrides = vec![Override::Rate {
        charge: "api".into(),
        rate: Rate::dollars("5.00").unwrap(),
        window: Window {
            from: Some(day(2026, 1, 16)),
            ..Window::default()
        },
    }];
    c.billing.proration = Some(pricelab_pricing::Proration::NewPriceOnly);
    let u = [
        usage(day(2026, 1, 10), "calls", "", 1),
        usage(day(2026, 1, 20), "calls", "", 1),
    ];
    // the new Price sees only the one call after the swap: 1 / 10 rounded up = 1 unit at
    // $5.00 = $5.00 (not ceil(2/10) - ceil(1/10) = 0 units)
    assert_eq!(statement(&c, &u, day(2026, 2, 1)).unwrap().total, 500);
}

#[test]
fn a_counter_with_a_price_change_it_cannot_cut_by_day_is_refused() {
    let mut c = fixtures::volume_tiers();
    c.list.charges[0].price = pricelab_pricing::Price::PerUnit {
        rate: Rate::cents(1),
    };
    // a swap at 10:00 on the period's first day: the counter's parts start at midnight
    c.overrides = vec![Override::Rate {
        charge: "api".into(),
        rate: Rate::cents(2),
        window: Window {
            from: Some(day(2026, 1, 1)),
            from_time: chrono::NaiveTime::from_hms_opt(10, 0, 0),
            ..Window::default()
        },
    }];
    c.billing.proration = Some(pricelab_pricing::Proration::CreateProrations);
    let u = [fixtures::usage_at(day(2026, 1, 1), 9, 0, "calls", 100)];
    let err = statement(&c, &u, day(2026, 2, 1)).unwrap_err().to_string();
    assert!(err.contains("changes price twice on one day"), "{err}");
}
