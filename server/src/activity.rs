//! every outside call pricelab makes (stripe, metronome, the llm) lands here,
//! so the "under the hood" panel can show reviewers what happens and why.

use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub id: u64,
    #[serde(skip)]
    pub ws: String,
    pub at_ms: i64,
    pub service: &'static str,
    pub method: String,
    pub path: String,
    pub what: String,
    pub why: String,
    pub status: u16,
    pub ms: u64,
    pub object: Option<String>,
}

struct Log {
    next: u64,
    items: VecDeque<Entry>,
    totals: [u64; 3],
}

fn log() -> &'static Mutex<Log> {
    static L: OnceLock<Mutex<Log>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(Log { next: 1, items: VecDeque::new(), totals: [0; 3] }))
}

pub fn record(ws: &str, service: &'static str, method: &str, path: &str, why: &str, status: u16, ms: u64, object: Option<String>) {
    let clean = path.split('?').next().unwrap_or(path).to_string();
    let what = describe(service, method, &clean);
    let mut l = log().lock().unwrap();
    let id = l.next;
    l.next += 1;
    let idx = match service {
        "stripe" => 0,
        "metronome" => 1,
        _ => 2,
    };
    l.totals[idx] += 1;
    l.items.push_back(Entry {
        id,
        ws: ws.to_string(),
        at_ms: chrono::Utc::now().timestamp_millis(),
        service,
        method: method.to_string(),
        path: clean,
        what,
        why: why.to_string(),
        status,
        ms,
        object,
    });
    while l.items.len() > 2000 {
        l.items.pop_front();
    }
}

pub fn since(ws: &str, after: u64, limit: usize) -> (Vec<Entry>, [u64; 3], u64) {
    let l = log().lock().unwrap();
    let mine: Vec<&Entry> = l.items.iter().filter(|e| e.ws == ws).collect();
    let mut totals = [0u64; 3];
    for e in &mine {
        totals[match e.service { "stripe" => 0, "metronome" => 1, _ => 2 }] += 1;
    }
    let items: Vec<Entry> = mine.into_iter().filter(|e| e.id > after).take(limit).cloned().collect();
    (items, totals, l.next - 1)
}

/// endpoint in plain words
fn describe(service: &str, method: &str, path: &str) -> String {
    let p = path;
    let seg = |i: usize| p.split('/').nth(i).unwrap_or("");
    let s = match service {
        "stripe" => match (method, p) {
            (_, "/v1/invoices/create_preview") => "Invoice preview: Stripe prices a bill that does not exist yet",
            ("POST", "/v1/billing/meter_events") => "Meter event: usage reported to a billing meter",
            (_, x) if x.contains("event_summaries") => "Meter usage summary for one customer",
            ("GET", "/v1/billing/meters") => "List billing meters",
            ("POST", "/v1/billing/meters") => "Create a billing meter",
            ("POST", "/v1/billing/credit_grants") => "Credit grant: credits that pay metered prices",
            ("GET", "/v1/billing/credit_grants") => "List credit grants",
            (_, "/v1/billing/credit_balance_summary") => "Credit balance summary",
            (_, "/v1/billing/credit_balance_transactions") => "Credit ledger entries",
            ("POST", "/v1/billing/alerts") => "Billing alert on a meter",
            ("POST", "/v1/subscription_schedules") => "Subscription schedule from the live subscription",
            ("POST", x) if x.starts_with("/v1/subscription_schedules/") => "Schedule phases: today's price, then the new one at renewal",
            ("GET", x) if x.starts_with("/v1/subscription_schedules/") => "Read a subscription schedule",
            ("POST", "/v1/products") => "Create a product",
            ("GET", "/v1/products") => "List products",
            ("POST", "/v1/prices") => "Create a price",
            ("GET", "/v1/prices") => "Find prices by lookup key",
            ("POST", "/v1/test_helpers/test_clocks") => "Create a test clock",
            (_, x) if x.ends_with("/advance") => "Advance a test clock: Stripe runs the billing for that time",
            ("GET", x) if x.starts_with("/v1/test_helpers/test_clocks") => "Read test clocks",
            ("POST", "/v1/customers") => "Create a customer",
            ("GET", "/v1/customers") => "List customers",
            ("GET", x) if x.starts_with("/v1/customers/") => "Read a customer",
            ("POST", x) if x.starts_with("/v1/customers/") => "Update a customer",
            ("GET", "/v1/subscriptions") => "List a customer's subscriptions",
            ("POST", "/v1/subscriptions") => "Create a subscription",
            ("GET", x) if x.starts_with("/v1/subscriptions/") => "Read a subscription",
            ("GET", "/v1/invoices") => "List invoices",
            (_, x) if x.contains("/lines") => "Invoice line items",
            ("POST", "/v1/checkout/sessions") => "Checkout session for a credit top-up",
            ("GET", x) if x.starts_with("/v1/checkout/sessions/") => "Confirm the checkout was paid",
            ("POST", "/v1/payment_intents") => "Off-session payment for auto top-up",
            ("GET", "/v1/account") => "Read the connected account",
            ("POST", x) if x.contains("/payment_methods/") => "Attach a test card",
            _ => "",
        },
        "metronome" => match p {
            "/v1/ingest" => "Ingest token-level cost events",
            "/v1/usage/groups" => "Cost by model, read back from the ledger",
            "/v1/billable-metrics/create" => "Create a billable metric",
            x if x.starts_with("/v1/billable-metrics") => "List billable metrics",
            x if x.starts_with("/v1/customers") => "Cost ledger customer",
            "/v1/contract-pricing/rate-cards/create" => "Create a rate card",
            "/v1/contract-pricing/rate-cards/addRate" => "Add a rate to the rate card",
            "/v1/contract-pricing/products/create" => "Create a usage product",
            _ => "",
        },
        _ => "Structured pricing proposal from the model",
    };
    if s.is_empty() {
        format!("{} {}", method, seg(2))
    } else {
        s.to_string()
    }
}
