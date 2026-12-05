//! Billing invariants across currencies and independent spend blocks.
#![allow(clippy::unwrap_used)]

use pricelab_pricing::fixtures::{day, usage, volume_tiers};
use pricelab_pricing::{
    Anchor, Charge, Commit, Contract, Counts, Credits, Error, LineKind, Minimum, Price, Qty, Rate,
    Timing, contract_words, statement,
};
use proptest::prelude::*;
use serde_json::{json, to_value};
use std::collections::BTreeMap;

fn agreement(eur: i64, inr: i64) -> Contract {
    let mut contract = volume_tiers();
    contract.list.currency = "eur".into();
    let charge = &mut contract.list.charges[0];
    charge.price = Price::PerUnit {
        rate: Rate(eur * 1_000_000),
    };
    let mut regional = charge.clone();
    regional.id = "regional".into();
    regional.currency = Some("inr".into());
    regional.price = Price::PerUnit {
        rate: Rate(inr * 1_000_000),
    };
    contract.list.charges.push(regional);
    contract
}

proptest! {
    #[test]
    fn currency_subtotals_sum_only_the_lines_in_their_currency(
        eur in 1..1000_i64, inr in 1..1000_i64,
        january in 1..10_000_i64, february in 1..10_000_i64,
    ) {
        let mut c = agreement(eur, inr);
        let cap = eur * january / 2;
        c.list.charges[0].cap = Some(cap);
        let u = [
            usage(day(2026, 1, 8), "calls", "", january),
            usage(day(2026, 2, 9), "calls", "", february),
        ];
        let s = statement(&c, &u, day(2026, 3, 1)).unwrap();
        let mut all = BTreeMap::new();
        prop_assert_eq!(s.invoices.len(), 2);
        for (invoice, count) in s.invoices.iter().zip([january, february]) {
            let mut by_currency = BTreeMap::new();
            for line in &invoice.lines {
                let currency = line.currency.as_ref().unwrap();
                *by_currency.entry(currency.clone()).or_insert(0) += line.amount;
                *all.entry(currency.clone()).or_insert(0) += line.amount;
            }
            prop_assert_eq!(by_currency.get("eur"), Some(&(eur * count).min(cap)));
            prop_assert_eq!(by_currency.get("inr"), Some(&(inr * count)));
            prop_assert_eq!(invoice.totals_by_currency.as_ref(), Some(&by_currency));
            prop_assert!(to_value(invoice).unwrap().get("total").is_none());
        }
        prop_assert_eq!(s.totals_by_currency.as_ref(), Some(&all));
        prop_assert!(to_value(s).unwrap().get("total").is_none());
    }

    #[test]
    fn paying_at_signing_reduces_cash_due_without_reducing_eligible_spend(
        upfront in 0..100_000_i64, annual_target in 0..100_000_i64,
        first_period in 1..10_000_i64, rest in 1..10_000_i64,
    ) {
        let mut c = agreement(3, 1);
        c.list.charges.pop();
        c.billing.every_months = 6;
        c.commit = Some(Commit {
            years: vec![annual_target],
            currency: None,
            prepaid: Some(upfront),
            counts: Counts::Usage,
        });
        let u = [
            usage(day(2026, 1, 8), "calls", "", first_period),
            usage(day(2026, 7, 8), "calls", "", rest),
        ];
        let s = statement(&c, &u, day(2027, 1, 1)).unwrap();
        let gross = (first_period + rest) * 3;
        let cash_after_signing = (gross - upfront).max(0);
        let true_up = (annual_target - gross).max(0);
        prop_assert_eq!(s.total, upfront + cash_after_signing + true_up);
        let actual_true_up: i64 = s.invoices.iter().flat_map(|i| &i.lines)
            .filter(|line| line.kind == LineKind::TrueUp).map(|line| line.amount).sum();
        prop_assert_eq!(actual_true_up, true_up);
    }

    #[test]
    fn opting_in_to_one_currency_keeps_the_legacy_scalar_total(
        cents in 1..1000_i64, count in 1..10_000_i64,
    ) {
        let mut c = agreement(cents, 1);
        c.list.charges.pop();
        let u = [usage(day(2026, 1, 8), "calls", "", count)];
        let to = day(2026, 2, 1);
        let before = statement(&c, &u, to).unwrap();
        c.list.charges[0].currency = Some("eur".into());
        let after = statement(&c, &u, to).unwrap();
        prop_assert_eq!(after.total, count * cents);
        prop_assert_eq!(before.total, after.total);
        prop_assert_eq!(before.invoices[0].total, after.invoices[0].total);
        prop_assert!(after.totals_by_currency.is_none());
    }
}

#[test]
fn funding_credits_caps_minimum_and_true_up_share_only_their_own_currency() {
    let mut c = agreement(8, 20);
    c.billing.every_months = 12;
    c.billing.anchor = Anchor::Anniversary;
    c.list.charges[0].cap = Some(600);
    c.credits = Some(Credits {
        charge: c.list.charges[0].id.clone(),
        grant: Qty::units(20),
        currency: None,
        price: 90,
        rollover: 0,
        max_balance: None,
    });
    c.commit = Some(Commit {
        years: vec![1_000],
        currency: Some("eur".into()),
        prepaid: Some(500),
        counts: Counts::All,
    });
    c.minimum = Some(Minimum {
        per_period: 3_000,
        currency: Some("inr".into()),
        counts: Counts::All,
    });

    let signing = statement(&c, &[], c.start).unwrap();
    assert_eq!(signing.invoices.len(), 1);
    assert_eq!(signing.invoices[0].issued_on, c.start);
    assert_eq!(signing.invoices[0].lines[0].kind, LineKind::CommitFunding);
    assert_eq!(signing.invoices[0].lines[0].amount, 500);

    let u = [usage(day(2026, 8, 1), "calls", "", 100)];
    let result = statement(&c, &u, day(2027, 1, 1)).unwrap();
    let invoice = &result.invoices[1];
    let lines: Vec<_> = invoice
        .lines
        .iter()
        .map(|l| (l.kind, l.currency.as_deref(), l.amount))
        .collect();
    assert_eq!(
        lines,
        [
            (LineKind::Credits, Some("eur"), 90),
            (LineKind::Usage, Some("eur"), 640),
            (LineKind::Cap, Some("eur"), -40),
            (LineKind::Usage, Some("inr"), 2_000),
            (LineKind::Minimum, Some("inr"), 1_000),
            (LineKind::CommitDrawdown, Some("eur"), -500),
            (LineKind::TrueUp, Some("eur"), 310),
        ]
    );
    assert_eq!(
        to_value(invoice).unwrap()["totals_by_currency"],
        json!({"eur": 500, "inr": 3_000})
    );
    assert_eq!(
        to_value(&result).unwrap()["totals_by_currency"],
        json!({"eur": 1_000, "inr": 3_000})
    );
    let words = contract_words(&c).join(" ");
    assert!(words.contains("EUR 5.00 is paid once at signing"));
    assert!(words.contains("INR 30.00"));
    c.credits.as_mut().unwrap().currency = Some("inr".into());
    assert_eq!(
        c.validate(),
        Err(Error::Invalid(
            "credits.currency must match the covered charge currency".into()
        ))
    );
}

#[test]
fn advance_fees_and_funding_share_one_signing_invoice() {
    let mut c = agreement(1, 1);
    c.list.charges.clear();
    c.list.charges.push(Charge {
        id: "platform".into(),
        label: "Platform".into(),
        price: Price::Flat { amount: 75 },
        unit: None,
        currency: None,
        included: None,
        cap: None,
        per_tenant: false,
    });
    c.billing.fixed_fees = Timing::Advance;
    c.commit = Some(Commit {
        years: vec![500],
        currency: None,
        prepaid: Some(500),
        counts: Counts::Usage,
    });

    let s = statement(&c, &[], day(2026, 2, 1)).unwrap();
    assert_eq!(s.invoices.len(), 1);
    assert_eq!(s.invoices[0].issued_on, c.start);
    assert_eq!(s.invoices[0].total, 575);
    assert_eq!(s.invoices[0].lines[1].kind, LineKind::Fixed);
}

#[test]
fn independent_currencies_can_each_reach_the_minor_unit_limit() {
    let mut c = agreement(1, 1);
    for charge in &mut c.list.charges {
        charge.unit = None;
        charge.price = Price::Flat { amount: i64::MAX };
    }
    let s = statement(&c, &[], day(2026, 2, 1)).unwrap();
    let expected = BTreeMap::from([("eur".to_owned(), i64::MAX), ("inr".to_owned(), i64::MAX)]);
    assert_eq!(s.invoices[0].totals_by_currency.as_ref(), Some(&expected));
    assert_eq!(s.totals_by_currency.as_ref(), Some(&expected));
}
