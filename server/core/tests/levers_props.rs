//! the money found rules hold for any mix of findings: one dollar one lever, recovered never
//! exceeds found, dismissed counts nothing, and the input order does not change the number.

use pricelab_core::levers::{found, margin::loss_cents, Action, Basis, Finding, Lever};
use proptest::prelude::*;
use std::collections::BTreeMap;

fn finding(lever: Lever, customer: &str, month: usize, n: usize, cents: i64, numbers: serde_json::Value) -> Finding {
    Finding {
        id: format!("{}:{customer}:{month}:{n}", lever.id()),
        lever,
        customer: customer.into(),
        customer_name: customer.into(),
        month,
        month_label: format!("m{month}"),
        found_cents: cents,
        basis: Basis::Estimate,
        explanation: String::new(),
        action: Action { kind: "x".into(), steps: String::new(), route: String::new(), needs_approval: false },
        numbers,
    }
}

#[derive(Debug, Clone)]
struct Cell {
    billed: i64,
    cost_micros: i64,
    target: u32,
    revenue: Vec<i64>,
    unpaid: Option<i64>,
    savings: Vec<i64>,
}

fn cell() -> impl Strategy<Value = Cell> {
    (0i64..200_000, 0i64..3_000_000_000, 0u32..10_000, prop::collection::vec(0i64..80_000, 0..3), prop::option::of(0u32..=100), prop::collection::vec(0u32..=100, 0..3)).prop_map(
        |(billed, cost_micros, target, revenue, unpaid_pct, savings_pct)| {
            let cost_cents = cost_micros / 10_000;
            Cell {
                billed,
                cost_micros,
                target,
                revenue,
                unpaid: unpaid_pct.map(|p| cost_cents * i64::from(p) / 100),
                savings: savings_pct.into_iter().map(|p| cost_cents * i64::from(p) / 100).collect(),
            }
        },
    )
}

fn findings_of(cells: &[Cell]) -> Vec<Finding> {
    let mut out = vec![];
    // one customer per cell: an L1 finding over the whole window (the loss below zero), and
    // revenue, unpaid and saving findings spread over its three months
    for (i, c) in cells.iter().enumerate() {
        let who = format!("cus_{i}");
        if loss_cents(c.billed, c.cost_micros).unwrap().is_some() || c.target > 0 {
            let loss = loss_cents(c.billed, c.cost_micros).unwrap().unwrap_or(0);
            out.push(finding(Lever::Margin, &who, 2, 0, loss, serde_json::json!({"billed_cents": c.billed, "cost_micros": c.cost_micros, "target_bps": c.target})));
        }
        for (n, r) in c.revenue.iter().enumerate() {
            let lever = if n % 2 == 0 { Lever::Discounts } else { Lever::Unbilled };
            out.push(finding(lever, &who, n % 3, n, *r, serde_json::json!({})));
        }
        if let Some(u) = c.unpaid {
            out.push(finding(Lever::Unpaid, &who, 1, 0, u, serde_json::json!({})));
        }
        for (n, s) in c.savings.iter().enumerate() {
            out.push(finding(Lever::ModelSavings, &who, n % 3, n, *s, serde_json::json!({})));
        }
    }
    out
}

fn by_cell(counted: &[found::Counted]) -> BTreeMap<String, Vec<&found::Counted>> {
    let mut m: BTreeMap<String, Vec<&found::Counted>> = BTreeMap::new();
    for c in counted {
        m.entry(c.customer.clone()).or_default().push(c);
    }
    m
}

proptest! {
    #[test]
    fn a_dollar_is_counted_by_one_lever_only(cells in prop::collection::vec(cell(), 1..12)) {
        let fs = findings_of(&cells);
        let counted = found::attribute(&fs, &BTreeMap::new()).unwrap();
        for c in &counted {
            prop_assert!(c.counted_cents >= 0);
            prop_assert!(c.counted_cents <= c.found_cents.max(0), "{} counts more than it found", c.id);
        }
        for cell in by_cell(&counted).values() {
            let m_found: i64 = cell.iter().filter(|c| c.lever == Lever::Margin).map(|c| c.found_cents).sum();
            let s_found: i64 = cell.iter().filter(|c| c.lever == Lever::ModelSavings).map(|c| c.found_cents).sum();
            let both: i64 = cell.iter().filter(|c| matches!(c.lever, Lever::Margin | Lever::ModelSavings)).map(|c| c.counted_cents).sum();
            // the loss and the cost saving do not stack
            prop_assert!(both <= m_found.max(s_found));
        }
    }

    #[test]
    fn a_revenue_leak_never_grows_the_margin_gap(cells in prop::collection::vec(cell(), 1..8), extra in 1i64..100_000) {
        let fs = findings_of(&cells);
        let before = found::attribute(&fs, &BTreeMap::new()).unwrap();
        let mut more = fs.clone();
        more.push(finding(Lever::Discounts, "cus_0", 0, 99, extra, serde_json::json!({})));
        let after = found::attribute(&more, &BTreeMap::new()).unwrap();
        let margin = |v: &[found::Counted]| v.iter().filter(|c| c.lever == Lever::Margin && c.customer == "cus_0").map(|c| c.counted_cents).sum::<i64>();
        prop_assert!(margin(&after) <= margin(&before));
    }

    #[test]
    fn recovered_never_exceeds_found_and_dismissed_counts_nothing(cells in prop::collection::vec(cell(), 1..8), picks in prop::collection::vec((0usize..64, 0u8..4, 0i64..500_000), 0..10)) {
        let fs = findings_of(&cells);
        let mut marks = BTreeMap::new();
        for (i, state, rec) in picks {
            if let Some(f) = fs.get(i % fs.len().max(1)) {
                let state = [found::State::Open, found::State::Actioned, found::State::Recovered, found::State::Dismissed][usize::from(state)];
                marks.insert(f.id.clone(), found::Mark { state, recovered_cents: rec });
            }
        }
        for c in found::attribute(&fs, &marks).unwrap() {
            prop_assert!(c.recovered_cents >= 0 && c.recovered_cents <= c.counted_cents);
            if c.state == found::State::Dismissed {
                prop_assert_eq!(c.counted_cents, 0);
            }
        }
    }

    #[test]
    fn the_order_findings_arrive_in_does_not_change_the_number(cells in prop::collection::vec(cell(), 1..8), seed in any::<u64>()) {
        let fs = findings_of(&cells);
        let mut shuffled = fs.clone();
        // a cheap deterministic shuffle
        let n = shuffled.len();
        let mut s = seed;
        for i in (1..n).rev() {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let j = usize::try_from(s >> 33).unwrap_or(0) % (i + 1);
            shuffled.swap(i, j);
        }
        prop_assert_eq!(found::attribute(&fs, &BTreeMap::new()).unwrap(), found::attribute(&shuffled, &BTreeMap::new()).unwrap());
    }
}
