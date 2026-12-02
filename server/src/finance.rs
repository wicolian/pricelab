//! finance context from slack (enterprise). pricelab reads recent messages in the
//! channels a person picks, and the model pulls out what pricing has to respect:
//! promised discounts, custom deals, plan exceptions, renewal dates and cost notes,
//! each tied to a customer and linked to its message. nothing is posted to slack,
//! and no message text is kept beyond the extracted notes.

use crate::{config::Config, llm, sync::Snapshot};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// the smallest read scopes: list channels and read their history, public and private ones the app was added to
pub const SCOPES: &str = "channels:read,channels:history,groups:read,groups:history";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Note {
    pub id: String,
    /// price_lock, custom_deal, discount, exception, renewal, cost
    pub kind: String,
    pub customer_id: Option<String>,
    pub customer: String,
    pub summary: String,
    /// yyyy-mm-dd, when the note stops applying
    pub until: Option<String>,
    pub channel: String,
    pub link: Option<String>,
    #[serde(default)]
    pub fictional: bool,
    #[serde(default)]
    pub edited: bool,
}

impl Note {
    /// a note that keeps a customer where they are: a price lock or a custom deal that has not ended
    pub fn holds(&self, today: &str) -> bool {
        matches!(self.kind.as_str(), "price_lock" | "custom_deal") && self.until.as_deref().map(|u| u >= today).unwrap_or(true)
    }
}

/// customers the switch must leave alone today, with the note that says why
pub fn holds<'a>(notes: &'a [Note], today: &str) -> Vec<(&'a str, &'a Note)> {
    notes.iter().filter(|n| n.holds(today)).filter_map(|n| n.customer_id.as_deref().map(|c| (c, n))).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Link {
    pub team: String,
    pub team_url: String,
    /// sealed bot token
    pub token: String,
    pub channels: Vec<(String, String)>,
    pub read_at: Option<i64>,
}

pub fn key(ws: &str) -> String {
    format!("slack:{ws}")
}

#[derive(Clone, Debug, Default)]
pub struct Setup {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

impl Setup {
    pub fn from_env() -> Setup {
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Setup { client_id: env("PRICELAB_SLACK_CLIENT_ID"), client_secret: env("PRICELAB_SLACK_CLIENT_SECRET") }
    }
    pub fn ready(&self) -> bool {
        self.client_id.is_some() && self.client_secret.is_some()
    }
}

pub fn authorize_url(client_id: &str, state: &str, redirect: &str) -> String {
    let mut u = reqwest::Url::parse("https://slack.com/oauth/v2/authorize").unwrap();
    u.query_pairs_mut().append_pair("client_id", client_id).append_pair("scope", SCOPES).append_pair("state", state).append_pair("redirect_uri", redirect);
    u.to_string()
}

async fn call(token: &str, method: &str, params: &[(&str, &str)]) -> Result<Value> {
    let v: Value = reqwest::Client::new()
        .get(format!("https://slack.com/api/{method}"))
        .bearer_auth(token)
        .query(params)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?
        .json()
        .await?;
    if !v["ok"].as_bool().unwrap_or(false) {
        bail!("Slack {method}: {}", v["error"].as_str().unwrap_or("error"));
    }
    Ok(v)
}

/// swap the code for a bot token. returns (token, team name, team url)
pub async fn exchange(setup: &Setup, code: &str, redirect: &str) -> Result<(String, String, String)> {
    let (Some(id), Some(secret)) = (&setup.client_id, &setup.client_secret) else { bail!("Slack is not set up on this server") };
    let v: Value = reqwest::Client::new()
        .post("https://slack.com/api/oauth.v2.access")
        .basic_auth(id, Some(secret))
        .form(&[("code", code), ("redirect_uri", redirect)])
        .send()
        .await?
        .json()
        .await?;
    if !v["ok"].as_bool().unwrap_or(false) {
        bail!("Slack did not accept the sign-in: {}", v["error"].as_str().unwrap_or("error"));
    }
    let token = v["access_token"].as_str().ok_or_else(|| anyhow!("Slack sent no token"))?.to_string();
    let who = call(&token, "auth.test", &[]).await?;
    Ok((token, v["team"]["name"].as_str().unwrap_or("Slack").to_string(), who["url"].as_str().unwrap_or("").to_string()))
}

pub async fn channels(token: &str) -> Result<Vec<Value>> {
    let v = call(token, "conversations.list", &[("types", "public_channel,private_channel"), ("exclude_archived", "true"), ("limit", "200")]).await?;
    Ok(v["channels"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|c| json!({"id": c["id"], "name": c["name"], "is_private": c["is_private"], "is_member": c["is_member"], "members": c["num_members"]}))
        .collect())
}

/// one message as the model sees it. the text is only held in memory for the extraction
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub channel: String,
    pub ts: String,
    pub text: String,
    pub link: Option<String>,
}

pub async fn read(link: &Link, token: &str, days: i64) -> Result<Vec<Message>> {
    let oldest = (chrono::Utc::now().timestamp() - days * 86_400).to_string();
    let mut out = vec![];
    for (id, name) in &link.channels {
        let v = call(token, "conversations.history", &[("channel", id), ("oldest", &oldest), ("limit", "200")]).await?;
        for m in v["messages"].as_array().cloned().unwrap_or_default() {
            let text = m["text"].as_str().unwrap_or("").trim().to_string();
            let ts = m["ts"].as_str().unwrap_or("").to_string();
            if text.is_empty() || m["subtype"].is_string() {
                continue;
            }
            let link = (!link.team_url.is_empty()).then(|| format!("{}archives/{id}/p{}", link.team_url, ts.replace('.', "")));
            out.push(Message { channel: name.clone(), ts, text, link });
        }
    }
    Ok(out)
}

/// the model reads the messages and returns notes tied to known customers
pub async fn extract(ws: &str, cfg: &Config, snap: &Snapshot, messages: &[Message], fictional: bool) -> Result<Vec<Note>> {
    let key = cfg.llm_key.as_deref().ok_or_else(|| anyhow!("Reading Slack needs an AI key. Add one on the workspace page"))?;
    let customers: Vec<Value> = snap.customers.iter().map(|c| json!({"id": c.id, "name": c.name, "plan": c.plan_name})).collect();
    let msgs: Vec<Value> = messages.iter().enumerate().map(|(i, m)| json!({"n": i, "channel": m.channel, "text": m.text})).collect();
    let note = json!({
        "type": "object", "additionalProperties": false,
        "required": ["message", "kind", "customer_id", "summary", "until"],
        "properties": {
            "message": {"type": "integer"},
            "kind": {"type": "string", "enum": ["price_lock", "custom_deal", "discount", "exception", "renewal", "cost"]},
            "customer_id": {"type": ["string", "null"]},
            "summary": {"type": "string"},
            "until": {"type": ["string", "null"]}
        }
    });
    let schema = json!({"type": "object", "additionalProperties": false, "required": ["notes"], "properties": {"notes": {"type": "array", "items": note}}});
    let v = llm::stream_json(
        llm::Call {
            ws,
            cfg,
            key,
            purpose: "Finance context: pull deals, price locks and renewal dates out of the picked Slack channels",
            system: "you read a finance team's slack messages for a software business and list only what pricing changes must respect: \
                promised discounts, custom deals, price locks, plan exceptions, renewal dates and cost notes. \
                tie each to a customer from the list by id when the message names one, else null. \
                summary: one short plain sentence in sentence case, no quotes from the message, no names of people. \
                until: the date it stops applying as yyyy-mm-dd when the message gives one, else null. skip chatter.",
            user: json!({"today": chrono::Utc::now().format("%Y-%m-%d").to_string(), "customers": customers, "messages": msgs}).to_string(),
            schema_name: "finance_notes",
            schema,
        },
        |_| {},
    )
    .await?;
    let mut out = vec![];
    for (i, n) in v["notes"].as_array().cloned().unwrap_or_default().into_iter().enumerate() {
        let Some(m) = n["message"].as_u64().and_then(|x| messages.get(x as usize)) else { continue };
        let cid = n["customer_id"].as_str().filter(|id| snap.customers.iter().any(|c| &c.id == id)).map(String::from);
        let name = cid.as_ref().and_then(|id| snap.customers.iter().find(|c| &c.id == id)).map(|c| c.name.clone()).unwrap_or_else(|| "All customers".into());
        out.push(Note {
            id: format!("n{}", i + 1),
            kind: n["kind"].as_str().unwrap_or("exception").to_string(),
            customer_id: cid,
            customer: name,
            summary: n["summary"].as_str().unwrap_or("").to_string(),
            until: n["until"].as_str().map(String::from),
            channel: m.channel.clone(),
            link: m.link.clone(),
            fictional,
            edited: false,
        });
    }
    Ok(out)
}

/// the labelled fictional example the demo shows: messages a finance channel could hold,
/// about two of the demo's own customers. the same extraction runs on them
pub fn example_messages(snap: &Snapshot) -> Vec<Message> {
    let names: Vec<&str> = snap.customers.iter().filter(|c| c.subscription_id.is_some()).map(|c| c.name.as_str()).take(3).collect();
    let (a, b, c) = (names.first().copied().unwrap_or("Customer A"), names.get(1).copied().unwrap_or("Customer B"), names.get(2).copied().unwrap_or("Customer C"));
    let year = chrono::Utc::now().format("%Y").to_string().parse::<i32>().unwrap_or(2026) + 1;
    vec![
        Message { channel: "finance".into(), ts: "1".into(), text: format!("Heads up: {a} signed with a price lock on their current plan until 31 March {year}. No price changes before then."), link: None },
        Message { channel: "finance".into(), ts: "2".into(), text: format!("{b} renews on 15 February {year}. They asked for 15% off if they move to annual; sales agreed."), link: None },
        Message { channel: "deals".into(), ts: "3".into(), text: format!("{c} keeps the legacy seat price as part of the pilot deal, through 30 June {year}."), link: None },
        Message { channel: "finance".into(), ts: "4".into(), text: "Model costs went up about 20% this month after the switch to the larger model for grading.".into(), link: None },
        Message { channel: "random".into(), ts: "5".into(), text: "Lunch is here".into(), link: None },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(kind: &str, until: Option<&str>) -> Note {
        Note {
            id: "n1".into(),
            kind: kind.into(),
            customer_id: Some("cus_1".into()),
            customer: "Acme".into(),
            summary: "x".into(),
            until: until.map(String::from),
            channel: "finance".into(),
            link: None,
            fictional: false,
            edited: false,
        }
    }

    #[test]
    fn only_running_price_locks_and_deals_hold_a_customer_back() {
        let notes = vec![
            note("price_lock", Some("2027-03-31")),
            note("price_lock", Some("2026-01-01")),
            note("custom_deal", None),
            note("discount", Some("2027-03-31")),
            note("renewal", Some("2027-02-15")),
        ];
        let held: Vec<&str> = holds(&notes, "2026-12-02").iter().map(|(_, n)| n.kind.as_str()).collect();
        assert_eq!(held, vec!["price_lock", "custom_deal"]);
    }
}
