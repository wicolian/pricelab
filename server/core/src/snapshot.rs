// SPDX-License-Identifier: Apache-2.0
//! one read of a billing account: customers, their subscription, invoices and
//! meter usage for the last 3 months, plus the ai cost put on each month.
//! everything later (margin, proposals, replay) works off this snapshot.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DAY: i64 = 86_400;
pub const WINDOW: i64 = 30 * DAY;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meter {
    pub id: String,
    pub event_name: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Window {
    pub start: i64,
    pub end: i64,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Month {
    /// what stripe invoiced in this window (invoice totals)
    pub billed_cents: i64,
    /// what actually got paid
    pub paid_cents: i64,
    pub failed: bool,
    pub invoices: Vec<String>,
    /// meter event_name -> units
    pub usage: BTreeMap<String, f64>,
    pub cost_micros: i64,
    pub cost_by_feature: BTreeMap<String, i64>,
    pub cost_by_model: BTreeMap<String, i64>,
    pub tokens: i64,
    /// true when no cost events came in and the cost is usage x your unit cost
    #[serde(default)]
    pub cost_estimated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Customer {
    pub id: String,
    pub name: String,
    pub email: String,
    pub country: String,
    pub plan: String,
    pub plan_name: String,
    pub price_id: String,
    pub seats: i64,
    /// quantity on the current subscription item
    pub quantity: i64,
    /// items on the live subscription; the switch only moves single-item ones
    #[serde(default)]
    pub items: usize,
    pub mrr_cents: i64,
    pub currency: String,
    pub subscription_id: Option<String>,
    pub subscription_item_id: Option<String>,
    pub sub_status: String,
    pub period_end: i64,
    pub test_clock: Option<String>,
    pub discount_coupon: Option<String>,
    pub schedule_id: Option<String>,
    pub months: Vec<Month>,
    /// the customer's stripe metadata, used to map ai cost to them
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub account_id: String,
    pub account_name: String,
    pub as_of: i64,
    pub windows: Vec<Window>,
    pub meters: Vec<Meter>,
    pub customers: Vec<Customer>,
    pub synced_at: i64,
    pub stripe_calls: u32,
    pub took_ms: u128,
}

/// which part of a billing account belongs to the business being analysed.
/// `Some((key, value))`: only customers and products with that metadata, and
/// meters whose event name starts with "<value>_". pricelab's own objects never count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope(pub Option<(String, String)>);

impl Scope {
    /// meter event names that belong to the business being analysed
    pub fn meter_in_scope(&self, event_name: &str) -> bool {
        if event_name.starts_with("pricelab_") {
            return false;
        }
        match &self.0 {
            Some((_, v)) => event_name.starts_with(&format!("{v}_")),
            None => true,
        }
    }

    pub fn customer_in_scope(&self, c: &serde_json::Value) -> bool {
        if c["metadata"]["pricelab_role"].is_string() {
            return false;
        }
        match &self.0 {
            Some((k, v)) => c["metadata"][k].as_str() == Some(v.as_str()),
            None => true,
        }
    }

    /// products that belong to the business being analysed (pricelab's own billing products never do)
    pub fn product_in_scope(&self, p: &serde_json::Value) -> bool {
        if p["metadata"]["pricelab_role"].is_string() {
            return false;
        }
        match &self.0 {
            Some((k, v)) => p["metadata"][k].as_str() == Some(v.as_str()),
            None => true,
        }
    }
}
