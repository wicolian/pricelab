//! metronome side: token-level ai cost goes to one aggregate "cost ledger"
//! customer (the margin-tuning pattern from stripe's "where pricing is headed"
//! post), and outcome pricing gets a metronome rate card for contract deals.

use anyhow::{bail, Result};
use pricelab_core::connector::{BoxFuture, UsageAccount, UsageBilling, UsageCustomer};
use serde_json::{json, Value};

const BASE: &str = "https://api.metronome.com";
pub const LEDGER_ALIAS: &str = "pricelab-cost-ledger";
pub const COST_EVENT: &str = "pricelab_ai_cost";
pub const COST_METRIC: &str = "pricelab ai cost (micro usd)";

#[derive(Clone)]
pub struct Metronome {
    http: reqwest::Client,
    key: String,
    purpose: std::sync::Arc<str>,
    owner: std::sync::Arc<str>,
    /// only reads: GET, plus the usage queries metronome serves as POST
    read_only: bool,
}

impl Metronome {
    pub fn new(key: String) -> Self {
        Self { http: reqwest::Client::new(), key, purpose: std::sync::Arc::from(""), owner: std::sync::Arc::from(""), read_only: false }
    }

    pub fn owned_by(mut self, ws: &str) -> Metronome {
        self.owner = std::sync::Arc::from(ws);
        self
    }

    pub fn read_only(mut self) -> Metronome {
        self.read_only = true;
        self
    }

    pub fn why(&self, purpose: impl AsRef<str>) -> Metronome {
        let mut m = self.clone();
        m.purpose = std::sync::Arc::from(purpose.as_ref());
        m
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<Value> {
        let m = method.to_string();
        if self.read_only && !crate::providers::is_read_call("metronome", &m, path.split('?').next().unwrap_or(path)) {
            bail!("refused {m} {path}: this Metronome client is read only");
        }
        let mut req = self.http.request(method, format!("{BASE}{path}")).bearer_auth(&self.key);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let started = std::time::Instant::now();
        let res = req.send().await?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        crate::activity::record(
            &self.owner,
            "metronome",
            &m,
            path,
            &self.purpose,
            status.as_u16(),
            started.elapsed().as_millis() as u64,
            v["data"]["id"].as_str().map(String::from),
        );
        if !status.is_success() {
            bail!("Metronome {} on {}: {}", status.as_u16(), path, v["message"].as_str().unwrap_or(&text));
        }
        Ok(v)
    }

    pub async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.call(reqwest::Method::POST, path, Some(body)).await
    }
    pub async fn get(&self, path: &str) -> Result<Value> {
        self.call(reqwest::Method::GET, path, None).await
    }

    async fn find_metric(&self, name: &str) -> Result<Option<String>> {
        let mut next: Option<String> = None;
        for _ in 0..20 {
            let path = match &next {
                Some(n) => format!("/v1/billable-metrics?limit=100&next_page={n}"),
                None => "/v1/billable-metrics?limit=100".into(),
            };
            let v = self.get(&path).await?;
            for m in v["data"].as_array().cloned().unwrap_or_default() {
                if m["name"].as_str() == Some(name) {
                    return Ok(m["id"].as_str().map(String::from));
                }
            }
            next = v["next_page"].as_str().map(String::from);
            if next.is_none() {
                break;
            }
        }
        Ok(None)
    }

    /// billable metric summing a numeric property, grouped by the given keys
    pub async fn ensure_metric(&self, name: &str, event_type: &str, key: &str, groups: &[&str]) -> Result<String> {
        if let Some(id) = self.find_metric(name).await? {
            return Ok(id);
        }
        let group_keys: Vec<Vec<&str>> = groups.iter().map(|g| vec![*g]).collect();
        let mut filters = vec![json!({"name": key, "exists": true})];
        for g in groups {
            filters.push(json!({"name": g, "exists": true}));
        }
        let v = self
            .post(
                "/v1/billable-metrics/create",
                json!({
                    "name": name,
                    "event_type_filter": {"in_values": [event_type]},
                    "property_filters": filters,
                    "aggregation_type": "SUM",
                    "aggregation_key": key,
                    "group_keys": group_keys,
                }),
            )
            .await?;
        Ok(v["data"]["id"].as_str().unwrap_or_default().to_string())
    }

    pub async fn ensure_ledger_customer(&self) -> Result<String> {
        let v = self.get(&format!("/v1/customers?ingest_alias={LEDGER_ALIAS}")).await?;
        if let Some(id) = v["data"][0]["id"].as_str() {
            return Ok(id.to_string());
        }
        let v = self
            .post(
                "/v1/customers",
                json!({"name": "pricelab ai cost ledger", "ingest_aliases": [LEDGER_ALIAS]}),
            )
            .await?;
        Ok(v["data"]["id"].as_str().unwrap_or_default().to_string())
    }

    /// send up to 100 events per call
    pub async fn ingest(&self, events: &[Value]) -> Result<usize> {
        let mut sent = 0;
        for chunk in events.chunks(100) {
            self.post("/v1/ingest", Value::Array(chunk.to_vec())).await?;
            sent += chunk.len();
        }
        Ok(sent)
    }

    /// cost per model from the ledger, straight out of metronome
    pub async fn cost_by_model(&self, customer_id: &str, metric_id: &str, from: i64, to: i64) -> Result<Vec<(String, f64)>> {
        let fmt = |t: i64| {
            chrono::DateTime::from_timestamp(t / 86400 * 86400, 0).unwrap().format("%Y-%m-%dT00:00:00Z").to_string()
        };
        let v = self
            .post(
                "/v1/usage/groups",
                json!({
                    "customer_id": customer_id,
                    "billable_metric_id": metric_id,
                    "window_size": "NONE",
                    "starting_on": fmt(from),
                    "ending_before": fmt(to + 86400),
                    "group_key": ["model"],
                }),
            )
            .await?;
        let mut out = vec![];
        for row in v["data"].as_array().cloned().unwrap_or_default() {
            let model = row["group_value"].as_str().unwrap_or("other").to_string();
            let val = row["value"].as_f64().unwrap_or(0.0);
            out.push((model, val));
        }
        Ok(out)
    }

    /// outcome pricing as a metronome rate card: one usage product per outcome
    pub async fn create_outcome_rate_card(&self, name: &str, rates: &[(String, String, f64)]) -> Result<Value> {
        let card = self.post("/v1/contract-pricing/rate-cards/create", json!({"name": name})).await?;
        let card_id = card["data"]["id"].as_str().unwrap_or_default().to_string();
        let start = chrono::Utc::now().format("%Y-%m-%dT00:00:00Z").to_string();
        let mut products = vec![];
        for (label, event_type, cents) in rates {
            let metric = self
                .ensure_metric(&format!("{label} (count)"), event_type, "value", &[])
                .await?;
            let product = self
                .post(
                    "/v1/contract-pricing/products/create",
                    json!({"name": label, "type": "USAGE", "billable_metric_id": metric}),
                )
                .await?;
            let pid = product["data"]["id"].as_str().unwrap_or_default().to_string();
            self.post(
                "/v1/contract-pricing/rate-cards/addRate",
                json!({
                    "rate_card_id": card_id, "product_id": pid, "starting_at": start,
                    "entitled": true, "rate_type": "FLAT", "price": cents,
                }),
            )
            .await?;
            products.push(json!({"label": label, "product_id": pid, "billable_metric_id": metric, "price_cents": cents}));
        }
        Ok(json!({"rate_card_id": card_id, "name": name, "products": products}))
    }
}

/// metronome as a [`UsageBilling`] source: the first page of customers (with the ids
/// each answers to) and the billable metrics, read only
impl UsageBilling for Metronome {
    fn id(&self) -> &str {
        "metronome"
    }

    fn name(&self) -> &str {
        "Metronome"
    }

    fn read(&self) -> BoxFuture<'_, Result<UsageAccount>> {
        Box::pin(async move {
            let m = self.clone().read_only().why("Connect your data: Metronome customers and billable metrics");
            // both calls run, so the activity log shows both even when the first fails
            let customers = m.get("/v1/customers?limit=100").await;
            let metrics = m.get("/v1/billable-metrics?limit=100").await;
            let (c, b) = (customers?, metrics?);
            Ok(usage_account(&c, &b))
        })
    }
}

fn usage_account(customers: &Value, metrics: &Value) -> UsageAccount {
    let customers_out = customers["data"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let ext = c["external_id"].as_str().into_iter();
            let aliases = c["ingest_aliases"].as_array().into_iter().flatten().filter_map(|a| a.as_str());
            UsageCustomer { ids: ext.chain(aliases).map(String::from).collect() }
        })
        .collect();
    UsageAccount {
        customers: customers_out,
        more: customers["next_page"].is_string(),
        metrics: metrics["data"].as_array().map_or(0, Vec::len),
    }
}
