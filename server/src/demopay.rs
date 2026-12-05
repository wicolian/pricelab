//! the public demo's one writable step: a visitor starts the pricelab plan and pays with a
//! stripe test card. everything else on the demo stays view only.
//!
//! each visit is its own checkout and its own record, so one judge paying never shows "Paid"
//! to the next. the record flips to paid from the signed stripe webhook; when the webhook is
//! late, the page reads the finished session back from stripe and says so.
//! test mode only, a few checkouts per address, and at most a handful open at once.

use crate::{
    db::Db,
    outcome,
    stripe::{i, s, Form, Stripe},
};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

/// checkouts one address may start in ten minutes
const PER_IP: usize = 3;
/// checkouts the whole demo may have open (not paid, not expired) at once
const OPEN_MAX: usize = 25;
/// the first month's floor, charged up front so the payment happens now
pub const FIRST_CENTS: i64 = outcome::FLOOR_CENTS;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Visit {
    pub session: String,
    pub created: i64,
    /// "open", "paid"
    pub status: String,
    pub paid_at: Option<i64>,
    pub invoice: Option<String>,
    pub amount: i64,
    pub currency: String,
    pub card: Option<String>,
    /// "webhook" when the signed event set it, "read back" when the page asked stripe itself
    pub via: Option<String>,
    /// how many webhook events about this visit arrived (a repeat changes nothing else)
    #[serde(default)]
    pub events: u32,
}

/// recent checkout starts per address, and the open ones, in memory
#[derive(Default)]
pub struct Limits {
    by_ip: Mutex<HashMap<String, Vec<i64>>>,
}

fn key(visit: &str) -> String {
    format!("demo_visit:{visit}")
}

pub fn get(db: &Db, visit: &str) -> Result<Option<Visit>> {
    if visit.len() != 32 || !visit.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(None);
    }
    db.get(&key(visit))
}

fn open_ids(db: &Db) -> Vec<String> {
    db.get::<Vec<String>>("demo_visits_open").ok().flatten().unwrap_or_default()
}

/// start a checkout for one visit: subscription mode on the revenue-share price, with the
/// first month's $9 floor as a one-time line, so stripe charges the card today
pub async fn start(st: &Stripe, db: &Db, limits: &Limits, base: &str, ip: &str) -> Result<(String, String)> {
    if st.key_mode() != "test" {
        return Err(anyhow!("Paying on the demo only works in a Stripe sandbox"));
    }
    let now = chrono::Utc::now().timestamp();
    {
        let mut by_ip = limits.by_ip.lock().unwrap();
        let v = by_ip.entry(ip.to_string()).or_default();
        v.retain(|t| now - t < 600);
        // with no address header every visitor would share one bucket: then only the open cap holds
        let cap = if ip == "unknown" { OPEN_MAX } else { PER_IP };
        if v.len() >= cap {
            return Err(anyhow!("Too many checkouts from this address. Wait a few minutes, then try again"));
        }
        v.push(now);
    }
    // count the open ones; old ones fall off after their checkout expires (30 minutes)
    let mut open: Vec<String> = open_ids(db)
        .into_iter()
        .filter(|id| get(db, id).ok().flatten().is_some_and(|v| v.status == "open" && now - v.created < 1800))
        .collect();
    if open.len() >= OPEN_MAX {
        return Err(anyhow!("Many people are paying on the demo right now. Try again in a few minutes"));
    }
    let st = st.why("Demo: start the pricelab plan in Stripe Checkout (test mode)");
    let (_, price) = outcome::catalog(&st).await?;
    let visit = crate::mcp::new_token().chars().filter(|c| c.is_ascii_hexdigit()).take(32).collect::<String>();
    let visit = if visit.len() == 32 { visit } else { format!("{:032x}", rand_u128()) };
    let base = base.trim_end_matches('/');
    let f = Form::new()
        .set("mode", "subscription")
        .set("line_items[0][price]", &price)
        .set("line_items[1][price_data][currency]", "usd")
        .set("line_items[1][price_data][unit_amount]", FIRST_CENTS)
        .set("line_items[1][price_data][product_data][name]", "pricelab: first month, the $9 floor")
        .set("line_items[1][quantity]", 1)
        .set("allowed_payment_method_types[0]", "card")
        .set("success_url", format!("{base}/bill?visit={visit}&paid={{CHECKOUT_SESSION_ID}}"))
        .set("cancel_url", format!("{base}/bill?visit={visit}"))
        .set("expires_at", now + 1800)
        .set("metadata[pricelab_role]", "demo_checkout")
        .set("metadata[pricelab_visit]", &visit)
        .set("subscription_data[metadata][pricelab_role]", "demo_plan")
        .set("subscription_data[metadata][pricelab_visit]", &visit)
        .set("custom_text[submit][message]", "Test mode: use card 4242 4242 4242 4242, any future date, any CVC, and any address. You pay the $9 floor for the first month now; after that Stripe bills 1% of your revenue, at most $499.");
    let session = st.post("/v1/checkout/sessions", &f).await?;
    let url = s(&session["url"]);
    if url.is_empty() {
        return Err(anyhow!("Stripe returned no checkout link"));
    }
    db.put(&key(&visit), &Visit { session: s(&session["id"]), created: now, status: "open".into(), currency: "usd".into(), ..Default::default() })?;
    open.push(visit.clone());
    db.put("demo_visits_open", &open)?;
    Ok((visit, url))
}

fn rand_u128() -> u128 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    t ^ (std::process::id() as u128) << 64
}

/// mark a visit paid once. a repeat (same event again, or webhook after read back) only counts it
fn mark(db: &Db, visit: &str, via: &str, invoice: Option<String>, amount: i64, currency: &str, card: Option<String>, from_event: bool) -> Result<bool> {
    let Some(mut v) = get(db, visit)? else { return Ok(false) };
    if from_event {
        v.events += 1;
    }
    let changed = v.status != "paid";
    if changed {
        v.status = "paid".into();
        v.paid_at = Some(chrono::Utc::now().timestamp());
        v.via = Some(via.into());
        v.amount = amount;
        v.currency = currency.into();
        v.card = card;
    }
    if v.invoice.is_none() {
        v.invoice = invoice;
    }
    db.put(&key(visit), &v)?;
    Ok(changed)
}

/// read the session back from stripe; only a complete, paid session for this visit counts
async fn read_session(st: &Stripe, visit: &str, session_id: &str) -> Result<Option<(Option<String>, i64, String, Option<String>)>> {
    let st = st.why("Demo: check the finished checkout with Stripe");
    let sess = st.get(&format!("/v1/checkout/sessions/{session_id}"), &Form::new().set("expand[0]", "invoice")).await?;
    if sess["metadata"]["pricelab_visit"].as_str() != Some(visit) || sess["status"].as_str() != Some("complete") || sess["payment_status"].as_str() != Some("paid") {
        return Ok(None);
    }
    let inv = &sess["invoice"];
    let invoice = inv["id"].as_str().map(String::from).or(sess["invoice"].as_str().map(String::from));
    let amount = if inv.is_object() { i(&inv["amount_paid"]) } else { i(&sess["amount_total"]) };
    Ok(Some((invoice, amount, s(&sess["currency"]), None)))
}

/// webhook: checkout.session.completed with our role. reads the session back before trusting it
pub async fn on_session(st: &Stripe, db: &Db, obj: &serde_json::Value) -> Result<bool> {
    let (Some(visit), Some(id)) = (obj["metadata"]["pricelab_visit"].as_str(), obj["id"].as_str()) else { return Ok(false) };
    let Some(v) = get(db, visit)? else { return Ok(false) };
    if v.session != id {
        return Ok(false);
    }
    match read_session(st, visit, id).await? {
        Some((invoice, amount, cur, card)) => mark(db, visit, "webhook", invoice, amount, &cur, card, true),
        None => Ok(false),
    }
}

/// webhook: invoice.paid on a demo plan's subscription. reads the invoice back before trusting it
pub async fn on_invoice(st: &Stripe, db: &Db, obj: &serde_json::Value) -> Result<bool> {
    let visit = obj["parent"]["subscription_details"]["metadata"]["pricelab_visit"]
        .as_str()
        .or(obj["subscription_details"]["metadata"]["pricelab_visit"].as_str());
    let (Some(visit), Some(id)) = (visit, obj["id"].as_str()) else { return Ok(false) };
    if get(db, visit)?.is_none() {
        return Ok(false);
    }
    let inv = st.why("Demo: check a paid invoice with Stripe").get(&format!("/v1/invoices/{id}"), &Form::new()).await?;
    if inv["status"].as_str() != Some("paid") {
        return Ok(false);
    }
    mark(db, visit, "webhook", Some(id.to_string()), i(&inv["amount_paid"]), &s(&inv["currency"]), None, true)
}

/// the page polls this. after the visitor is back from checkout and no webhook came for
/// `wait` seconds, pricelab reads the session from stripe itself, and the page says so
pub async fn status(st: &Stripe, db: &Db, visit: &str, returned_session: Option<&str>, wait: i64) -> Result<Option<Visit>> {
    let Some(v) = get(db, visit)? else { return Ok(None) };
    if v.status == "paid" {
        return Ok(Some(v));
    }
    if let Some(sid) = returned_session {
        let now = chrono::Utc::now().timestamp();
        let since = db.get::<i64>(&format!("demo_back:{visit}"))?.unwrap_or_else(|| {
            let _ = db.put(&format!("demo_back:{visit}"), &now);
            now
        });
        if sid == v.session && now - since >= wait {
            if let Some((invoice, amount, cur, card)) = read_session(st, visit, sid).await? {
                mark(db, visit, "read back", invoice, amount, &cur, card, false)?;
            }
        }
    }
    get(db, visit)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the same paid event twice: the page changes once, the second only counts
    #[test]
    fn repeat_event_marks_paid_once() {
        let dir = std::env::temp_dir().join(format!("pricelab-demopay-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db = Db::open(&dir.join("t.db").display().to_string()).unwrap();
        let visit = "0123456789abcdef0123456789abcdef";
        db.put(&key(visit), &Visit { session: "cs_test_1".into(), status: "open".into(), ..Default::default() }).unwrap();
        assert!(mark(&db, visit, "webhook", Some("in_1".into()), 900, "usd", None, true).unwrap());
        let first = get(&db, visit).unwrap().unwrap();
        assert!(!mark(&db, visit, "webhook", Some("in_2".into()), 900, "usd", None, true).unwrap());
        let second = get(&db, visit).unwrap().unwrap();
        assert_eq!(second.status, "paid");
        assert_eq!(second.paid_at, first.paid_at);
        assert_eq!(second.invoice.as_deref(), Some("in_1"));
        assert_eq!(second.events, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
