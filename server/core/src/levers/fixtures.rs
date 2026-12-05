//! a fictional business that leaks money through all five levers, behind the same traits the
//! server uses ([`BillingSource`], [`CostStore`], [`RunStore`], [`LeverSource`]), with no
//! network. every name is made up. the golden test and the proptests run on it.
//!
//! five customers, three 30 day months from 1 Sep 2025:
//! - Varnow Labs, Pro $99: 100 agent runs a month on `opus-x` at $1.20 a run. below target
//!   (L1), and the workspace runs agent runs on `astra-y` at $0.50 (L12)
//! - Quellan Studio, Team $300 plus agent runs at $0.40: 60 runs recorded each month, the
//!   Stripe meter and the invoice show 54 (L4)
//! - Ostrick Systems, Pro $99 with LAUNCH20 (20% forever), agreed only until 16 Oct 2025 (L5)
//! - Delvane Cloud, Team $200, a 120 day trial (L11), also costs more than it pays (L1, which
//!   the trial's revenue then covers)
//! - Morrow Fintech, Pro $99, past due since 10 Nov 2025 and still using chat (L10)

use super::{Discount, Facts, LeverSource, MeterDay, MeterRule, Overdue, Preview, RunRow, RunStore, Terms, UsageLine};
use crate::connector::{BillingSource, BoxFuture};
use crate::cost::{CostEvent, CostRow, CostStore};
use crate::engine::{Qty, Rate};
use crate::snapshot::{Customer, Meter, Month, Snapshot, Window, DAY};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

/// 1 Sep 2025, 00:00 utc
pub const START: i64 = 1_756_684_800;
pub const AS_OF: i64 = START + 90 * DAY;

/// the fictional business
pub struct Leaky {
    pub snapshot: Snapshot,
    pub runs: Vec<RunRow>,
    pub facts: Facts,
}

fn day(n: i64) -> i64 {
    START + n * DAY
}

fn customer(id: &str, name: &str, plan: &str, status: &str, billed: [i64; 3], usage: &[(&str, [f64; 3])]) -> Customer {
    let months = (0..3)
        .map(|i| Month {
            billed_cents: billed[i],
            paid_cents: if status == "past_due" && i == 2 { 0 } else { billed[i] },
            failed: status == "past_due" && i == 2,
            invoices: vec![format!("in_{id}_{i}")],
            usage: usage.iter().map(|(m, v)| ((*m).to_string(), v[i])).collect(),
            ..Month::default()
        })
        .collect();
    Customer {
        id: id.into(),
        name: name.into(),
        email: format!("billing@{id}.example"),
        country: "US".into(),
        plan: plan.into(),
        plan_name: format!("tallow {plan}"),
        price_id: format!("price_{plan}"),
        seats: 1,
        quantity: 1,
        items: 1,
        mrr_cents: billed[0],
        currency: "usd".into(),
        subscription_id: Some(format!("sub_{id}")),
        subscription_item_id: Some(format!("si_{id}")),
        sub_status: status.into(),
        period_end: AS_OF + 5 * DAY,
        test_clock: None,
        discount_coupon: None,
        schedule_id: None,
        months,
        metadata: BTreeMap::new(),
    }
}

/// `per_window` runs at `micros` a run on days 5, 15 and 25 of each month
fn runs(customer: &str, feature: &str, model: &str, per_window: i64, micros: i64) -> Vec<RunRow> {
    let mut out = vec![];
    for w in 0..3 {
        for (k, d) in [5, 15, 25].into_iter().enumerate() {
            let n = per_window / 3 + i64::from(k == 0) * (per_window % 3);
            out.push(RunRow { customer: customer.into(), feature: feature.into(), model: model.into(), day: day(w * 30 + d), runs: n, cost_micros: n * micros });
        }
    }
    out
}

impl Leaky {
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn new() -> Leaky {
        let windows: Vec<Window> = (0..3)
            .map(|i| Window { start: day(i * 30), end: day(i * 30 + 30), label: ["Sep", "Oct", "Nov"][usize::try_from(i).unwrap_or(0)].to_string() })
            .collect();
        let meters = vec![
            Meter { id: "mtr_agent".into(), event_name: "agent_run".into(), display_name: "Agent runs".into() },
            Meter { id: "mtr_chat".into(), event_name: "chat".into(), display_name: "Chat".into() },
            Meter { id: "mtr_summary".into(), event_name: "summary".into(), display_name: "Summaries".into() },
        ];
        let customers = vec![
            customer("cus_varnow", "Varnow Labs", "pro", "active", [9_900; 3], &[("agent_run", [100.0; 3])]),
            customer("cus_quellan", "Quellan Studio", "team", "active", [32_160; 3], &[("agent_run", [54.0; 3])]),
            {
                let mut c = customer("cus_ostrick", "Ostrick Systems", "pro", "active", [7_920; 3], &[("summary", [10.0; 3])]);
                c.discount_coupon = Some("LAUNCH20".into());
                c
            },
            customer("cus_delvane", "Delvane Cloud", "team", "trialing", [0; 3], &[("summary", [40.0; 3])]),
            customer("cus_morrow", "Morrow Fintech", "pro", "past_due", [9_900; 3], &[("chat", [30.0; 3])]),
        ];
        let snapshot = Snapshot {
            account_id: "acct_tallow".into(),
            account_name: "tallow (fictional)".into(),
            as_of: AS_OF,
            windows,
            meters,
            customers,
            synced_at: AS_OF,
            stripe_calls: 0,
            took_ms: 0,
        };
        let mut all = vec![];
        all.extend(runs("cus_varnow", "agent_run", "opus-x", 100, 1_200_000));
        all.extend(runs("cus_quellan", "agent_run", "astra-y", 60, 500_000));
        all.extend(runs("cus_ostrick", "summary", "mini-z", 10, 50_000));
        all.extend(runs("cus_delvane", "summary", "mini-z", 40, 50_000));
        all.extend(runs("cus_morrow", "chat", "sonnet-q", 30, 400_000));

        let launch = Discount { coupon: "LAUNCH20".into(), name: "LAUNCH20".into(), percent_off_bps: Some(2_000), amount_off_cents: None, duration: "forever".into(), start: day(-60), end: None };
        let terms = vec![
            Terms {
                customer: "cus_ostrick".into(),
                subscription: "sub_cus_ostrick".into(),
                status: "active".into(),
                trial_start: None,
                trial_end: None,
                list_month_cents: 9_900,
                discounts: vec![launch],
                discount_until: Some(day(45)),
                term_source: Some("pricelab_term_end on the Stripe customer".into()),
                preview: Some(Preview { with_discount_cents: 7_920, without_discount_cents: 9_900 }),
                not_monthly: None,
            },
            Terms {
                customer: "cus_delvane".into(),
                subscription: "sub_cus_delvane".into(),
                status: "trialing".into(),
                trial_start: Some(day(-10)),
                trial_end: Some(day(110)),
                list_month_cents: 20_000,
                discounts: vec![],
                discount_until: None,
                term_source: None,
                preview: None,
                not_monthly: None,
            },
            Terms {
                customer: "cus_quellan".into(),
                subscription: "sub_cus_quellan".into(),
                status: "active".into(),
                trial_start: None,
                trial_end: None,
                list_month_cents: 30_000,
                discounts: vec![],
                discount_until: None,
                term_source: None,
                preview: None,
                not_monthly: None,
            },
        ];
        let rate = Rate::cents(40);
        let usage_lines = (0..2)
            .map(|w| UsageLine {
                customer: "cus_quellan".into(),
                meter: "agent_run".into(),
                invoice: format!("in_cus_quellan_{}", w + 1),
                period_start: day(w * 30),
                period_end: day(w * 30 + 30),
                quantity: Qty::units(54),
                rate: Some(rate),
            })
            .collect();
        let meter_days = (0..3)
            .flat_map(|w| [5, 15, 25].into_iter().map(move |d| MeterDay { customer: "cus_quellan".into(), meter: "agent_run".into(), day: day(w * 30 + d), value: Qty::units(18) }))
            .collect();
        let facts = Facts {
            terms_read: true,
            terms,
            overdue_read: true,
            lines_read: true,
            overdue: vec![Overdue { customer: "cus_morrow".into(), status: "past_due".into(), invoice: "in_cus_morrow_2".into(), due: day(70), amount_due_cents: 9_900 }],
            meters: vec![
                MeterRule { event_name: "agent_run".into(), formula: "sum".into(), rate: Some(rate) },
                MeterRule { event_name: "chat".into(), formula: "sum".into(), rate: None },
                MeterRule { event_name: "summary".into(), formula: "sum".into(), rate: None },
            ],
            usage_lines,
            meter_days,
            calls: 0,
        };
        Leaky { snapshot, runs: all, facts }
    }

    /// the snapshot with each month's ai cost put on from the cost store, as sync does it
    ///
    /// # Errors
    /// when the cost store fails (it does not)
    pub fn costed(&self) -> anyhow::Result<Snapshot> {
        let mut snap = ready(self.read())?;
        let rows: Vec<Vec<CostRow>> = snap.windows.iter().map(|w| self.costs_between(w.start, w.end)).collect::<anyhow::Result<_>>()?;
        crate::cost::attach(&mut snap.customers, &snap.windows.clone(), &rows, &BTreeMap::new());
        Ok(snap)
    }
}

impl Default for Leaky {
    fn default() -> Self {
        Leaky::new()
    }
}

/// runs a future that is ready at once (every fixture future is). no runtime needed
///
/// # Errors
/// when the future is not ready at once
pub fn ready<T>(fut: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    let mut fut = pin!(fut);
    match fut.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => v,
        Poll::Pending => Err(anyhow::anyhow!("the fixture future was not ready")),
    }
}

impl BillingSource for Leaky {
    fn id(&self) -> &'static str {
        "fixture"
    }

    fn read(&self) -> BoxFuture<'_, anyhow::Result<Snapshot>> {
        let s = self.snapshot.clone();
        Box::pin(async move { Ok(s) })
    }
}

impl CostStore for Leaky {
    fn insert_costs(&self, _events: &[CostEvent]) -> anyhow::Result<usize> {
        Ok(0)
    }

    fn costs_between(&self, from: i64, to: i64) -> anyhow::Result<Vec<CostRow>> {
        let mut rows: BTreeMap<(String, String, String), CostRow> = BTreeMap::new();
        for r in self.runs.iter().filter(|r| r.day >= from && r.day < to) {
            let row = rows.entry((r.customer.clone(), r.feature.clone(), r.model.clone())).or_insert_with(|| CostRow {
                customer: r.customer.clone(),
                feature: r.feature.clone(),
                model: r.model.clone(),
                cost_micros: 0,
                tokens: 0,
                events: 0,
            });
            row.cost_micros += r.cost_micros;
            row.events += r.runs;
        }
        Ok(rows.into_values().collect())
    }

    fn replace_source_costs(&self, _provider: &str, _from: i64, _to: i64, _events: &[CostEvent]) -> anyhow::Result<usize> {
        Ok(0)
    }

    fn cost_sources(&self) -> anyhow::Result<BTreeMap<String, crate::cost::SpendFeed>> {
        Ok(BTreeMap::new())
    }
}

impl RunStore for Leaky {
    fn runs_between(&self, from: i64, to: i64) -> anyhow::Result<Vec<RunRow>> {
        Ok(self.runs.iter().filter(|r| r.day >= from && r.day < to).cloned().collect())
    }
}

impl LeverSource for Leaky {
    fn facts<'a>(&'a self, _snap: &'a Snapshot) -> BoxFuture<'a, anyhow::Result<Facts>> {
        let f = self.facts.clone();
        Box::pin(async move { Ok(f) })
    }
}

/// the seven customers that lose money on the public pricelab demo (pipwick, made up), with
/// their 90 day totals as the demo's `losing_customers` tool returned them on 5 Dec 2026:
/// (name, plan, billed cents, ai cost in micro dollars). billed is spread evenly over the
/// three months; the cost sits in the first month, since L1 judges the window total
#[must_use]
pub fn demo_losers() -> Snapshot {
    const ROWS: [(&str, &str, i64, i64); 7] = [
        ("Uplander Logistics", "business", 570_000, 11_203_490_000),
        ("Yarrow Labs", "pro", 6_000, 349_450_000),
        ("Bluefin Studio", "pro", 6_000, 343_670_000),
        ("Pebble Labs", "pro", 6_000, 342_930_000),
        ("Fernhill Software", "team", 60_000, 719_850_000),
        ("Mosswood Cloud", "team", 60_000, 716_970_000),
        ("Yewbridge Logistics", "business", 570_000, 5_755_120_000),
    ];
    let windows: Vec<Window> = (0..3)
        .map(|i| Window { start: day(i * 30), end: day(i * 30 + 30), label: ["Sep", "Oct", "Nov"][usize::try_from(i).unwrap_or(0)].to_string() })
        .collect();
    let customers = ROWS
        .iter()
        .enumerate()
        .map(|(n, (name, plan, billed, cost))| {
            let mut c = customer(&format!("cus_demo{n}"), name, plan, "active", [billed / 3; 3], &[]);
            if let Some(m) = c.months.first_mut() {
                m.cost_micros = *cost;
                m.cost_by_feature.insert("agent_run".into(), *cost);
            }
            c
        })
        .collect();
    Snapshot {
        account_id: "acct_pipwick".into(),
        account_name: "pipwick (fictional demo)".into(),
        as_of: AS_OF,
        windows,
        meters: vec![],
        customers,
        synced_at: AS_OF,
        stripe_calls: 0,
        took_ms: 0,
    }
}
