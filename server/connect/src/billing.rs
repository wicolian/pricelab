//! stripe as a billing source: reads the connected account into one snapshot
//! (customers, their subscription, invoices and meter usage for the last 3
//! months). the server puts the ai cost on it afterwards.

use crate::stripe::{i, s, Form, Stripe};
use anyhow::Result;
use futures::{stream, StreamExt, TryStreamExt};
use pricelab_core::connector::{BillingSource, BoxFuture};
use pricelab_core::snapshot::{Customer, Meter, Month, Scope, Snapshot, Window, DAY, WINDOW};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};

fn label(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%b %-d").to_string()).unwrap_or_default()
}

/// read the account once. costs are not attached: every month starts at zero cost
pub async fn read(st: &Stripe, scope: &Scope) -> Result<Snapshot> {
    let st = &st.why("Margin check: read the account, meters, customers and test clocks");
    let t0 = std::time::Instant::now();
    let calls = AtomicU32::new(0);
    let count = |n: u32| {
        calls.fetch_add(n, Ordering::Relaxed);
    };

    // a restricted key without account access still works: the name falls back
    let acct = st.get("/v1/account", &Form::new()).await.unwrap_or(Value::Null);
    count(1);
    // a scoped workspace looks at one business inside the account: name it after that business
    let account_name = match &scope.0 {
        Some((_, v)) => v.clone(),
        None => acct["settings"]["dashboard"]["display_name"]
            .as_str()
            .or(acct["business_profile"]["name"].as_str())
            .unwrap_or("Stripe account")
            .to_string(),
    };

    let meters: Vec<Meter> = st
        .list_all("/v1/billing/meters", &Form::new().set("status", "active"))
        .await?
        .into_iter()
        .filter(|m| scope.meter_in_scope(m["event_name"].as_str().unwrap_or("")))
        .map(|m| Meter { id: s(&m["id"]), event_name: s(&m["event_name"]), display_name: s(&m["display_name"]) })
        .collect();
    count(1);

    // customers: the plain list skips customers that live on test clocks,
    // so also walk each clock
    let mut raw: Vec<Value> = st.list_all("/v1/customers", &Form::new()).await?;
    let mut clocks = st.list_all("/v1/test_helpers/test_clocks", &Form::new()).await?;
    // a crash test's simulated customers are not customers
    clocks.retain(|c| !s(&c["name"]).starts_with("pricelab crash test"));
    count(2 + clocks.len() as u32);
    let mut clock_time: HashMap<String, i64> = HashMap::new();
    for c in &clocks {
        clock_time.insert(s(&c["id"]), i(&c["frozen_time"]));
    }
    let clock_ids: Vec<String> = clocks.iter().map(|c| s(&c["id"])).collect();
    let per_clock: Vec<Vec<Value>> = stream::iter(clock_ids)
        .map(|id| async move { st.list_all("/v1/customers", &Form::new().set("test_clock", id)).await })
        .buffer_unordered(8)
        .try_collect()
        .await?;
    for list in per_clock {
        raw.extend(list);
    }
    let mut seen = std::collections::HashSet::new();
    raw.retain(|c| seen.insert(s(&c["id"])) && scope.customer_in_scope(c) && !c["deleted"].as_bool().unwrap_or(false));

    // "now" is the latest clock time among these customers, or the real now
    let real_now = chrono::Utc::now().timestamp();
    let as_of_raw = raw
        .iter()
        .filter_map(|c| c["test_clock"].as_str().and_then(|id| clock_time.get(id)).copied())
        .max()
        .unwrap_or(real_now)
        .min(real_now);
    let as_of = as_of_raw / DAY * DAY;
    let windows: Vec<Window> = (0..3)
        .map(|k| {
            let start = as_of - (3 - k) * WINDOW;
            let end = start + WINDOW;
            Window { start, end, label: format!("{} to {}", label(start), label(end - DAY)) }
        })
        .collect();

    let products: HashMap<String, Value> = st
        .list_all("/v1/products", &Form::new())
        .await?
        .into_iter()
        .filter(|p| scope.product_in_scope(p))
        .map(|p| (s(&p["id"]), p))
        .collect();
    count(1);

    let windows_ref = &windows;
    let meters_ref = &meters;
    let products_ref = &products;

    let mut customers: Vec<Customer> = stream::iter(raw.into_iter())
        .map(|c| async move { load_customer(st, &c, windows_ref, meters_ref, products_ref).await })
        .buffer_unordered(10)
        .try_collect::<Vec<(Customer, u32)>>()
        .await?
        .into_iter()
        .map(|(c, n)| {
            count(n);
            c
        })
        .collect();

    customers.sort_by(|a, b| a.name.cmp(&b.name));

    let snap = Snapshot {
        account_id: s(&acct["id"]),
        account_name,
        as_of,
        windows,
        meters,
        customers,
        synced_at: real_now,
        stripe_calls: calls.load(Ordering::Relaxed),
        took_ms: t0.elapsed().as_millis(),
    };
    Ok(snap)
}

/// a stripe account, scoped to one business, as a [`BillingSource`]
#[derive(Clone)]
pub struct StripeBilling {
    pub stripe: Stripe,
    pub scope: Scope,
}

impl BillingSource for StripeBilling {
    fn id(&self) -> &str {
        "stripe"
    }

    fn read(&self) -> BoxFuture<'_, Result<Snapshot>> {
        Box::pin(read(&self.stripe, &self.scope))
    }
}

async fn load_customer(
    st: &Stripe,
    c: &Value,
    windows: &[Window],
    meters: &[Meter],
    products: &HashMap<String, Value>,
) -> Result<(Customer, u32)> {
    let id = s(&c["id"]);
    let name = c["name"].as_str().unwrap_or("a customer");
    let st = &st.why(format!("Margin check: {name}, last 90 days of subscription, invoices and meter usage"));
    let mut calls = 0u32;
    let subs = st
        .list_all("/v1/subscriptions", &Form::new().set("customer", &id).set("status", "all").set("expand[0]", "data.discounts"))
        .await?;
    calls += 1;
    let sub = subs
        .iter()
        .find(|s| matches!(s["status"].as_str(), Some("active" | "past_due" | "trialing" | "unpaid")))
        .cloned();
    let (mut plan, mut plan_name, mut price_id, mut seats, mut mrr, mut currency) =
        (String::new(), String::new(), String::new(), 1i64, 0i64, "usd".to_string());
    let mut quantity = 1i64;
    let mut items = 0usize;
    let (mut sub_id, mut item_id, mut status, mut period_end, mut coupon, mut schedule) =
        (None, None, "none".to_string(), 0i64, None, None);
    if let Some(sub) = &sub {
        sub_id = Some(s(&sub["id"]));
        status = s(&sub["status"]);
        schedule = sub["schedule"].as_str().map(String::from);
        currency = s(&sub["currency"]);
        coupon = sub["discounts"][0]["coupon"]["id"]
            .as_str()
            .or(sub["discounts"][0]["source"]["coupon"].as_str())
            .map(String::from);
        items = sub["items"]["data"].as_array().map(|a| a.len()).unwrap_or(0);
        if let Some(item) = sub["items"]["data"].as_array().and_then(|a| a.first()) {
            item_id = Some(s(&item["id"]));
            let price = &item["price"];
            price_id = s(&price["id"]);
            period_end = i(&item["current_period_end"]);
            let q = item["quantity"].as_i64().unwrap_or(1);
            mrr = price["unit_amount"].as_i64().unwrap_or(0) * q;
            let product = products.get(price["product"].as_str().unwrap_or(""));
            plan_name = product.map(|p| s(&p["name"])).unwrap_or_default();
            plan = price["metadata"]["plan"]
                .as_str()
                .or(product.and_then(|p| p["metadata"]["plan"].as_str()))
                .or(price["lookup_key"].as_str())
                .unwrap_or("unknown")
                .to_string();
            seats = q;
            quantity = q;
        }
    }
    // churned or cancelled: fall back to the plan the customer was tagged with
    if plan.is_empty() {
        plan = c["metadata"]["plan"].as_str().unwrap_or("none").to_string();
        plan_name = products
            .values()
            .find(|p| p["metadata"]["plan"].as_str() == Some(plan.as_str()))
            .map(|p| s(&p["name"]))
            .unwrap_or_else(|| plan.clone());
    }
    if let Some(sv) = c["metadata"]["active_seats"].as_str().and_then(|v| v.parse::<i64>().ok()) {
        seats = sv.max(seats);
    }

    let mut months: Vec<Month> = windows.iter().map(|_| Month::default()).collect();
    let invoices = st
        .list_all(
            "/v1/invoices",
            &Form::new().set("customer", &id).set("created[gte]", windows[0].start),
        )
        .await?;
    calls += 1;
    for inv in invoices {
        if matches!(inv["status"].as_str(), Some("draft" | "void")) {
            continue;
        }
        let created = i(&inv["created"]);
        if let Some(wi) = windows.iter().position(|w| created >= w.start && created < w.end) {
            let m = &mut months[wi];
            m.billed_cents += i(&inv["total"]);
            m.paid_cents += i(&inv["amount_paid"]);
            if inv["status"].as_str() == Some("open") || inv["status"].as_str() == Some("uncollectible") {
                m.failed = true;
            }
            m.invoices.push(s(&inv["id"]));
        }
    }

    // usage: one daily summary call per meter, bucketed into the windows
    let start = windows[0].start;
    let end = windows[windows.len() - 1].end;
    for meter in meters {
        let rows = st
            .list_all(
                &format!("/v1/billing/meters/{}/event_summaries", meter.id),
                &Form::new()
                    .set("customer", &id)
                    .set("start_time", start)
                    .set("end_time", end)
                    .set("value_grouping_window", "day"),
            )
            .await?;
        calls += 1;
        for row in rows {
            let t = i(&row["start_time"]);
            let v = row["aggregated_value"].as_f64().unwrap_or(0.0);
            if let Some(wi) = windows.iter().position(|w| t >= w.start && t < w.end) {
                *months[wi].usage.entry(meter.event_name.clone()).or_default() += v;
            }
        }
    }

    let addr = &c["address"];
    Ok((
        Customer {
            id,
            name: c["name"].as_str().unwrap_or("unnamed").to_string(),
            email: s(&c["email"]),
            country: s(&addr["country"]),
            plan,
            plan_name,
            price_id,
            seats,
            quantity,
            items,
            mrr_cents: mrr,
            currency,
            subscription_id: sub_id,
            subscription_item_id: item_id,
            sub_status: status,
            period_end,
            test_clock: c["test_clock"].as_str().map(String::from),
            discount_coupon: coupon,
            schedule_id: schedule,
            months,
            metadata: c["metadata"]
                .as_object()
                .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
                .unwrap_or_default(),
        },
        calls,
    ))
}
