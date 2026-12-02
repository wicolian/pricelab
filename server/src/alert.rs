//! the weekly margin alert: after each weekly margin check, one message to a slack
//! incoming webhook. the webhook address is a secret (anyone with it can post), so it is
//! sealed with the server's key and only its last characters are shown. pricelab posts
//! only to slack's webhook host, never to an address someone types in.

use crate::margin::Analysis;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// a week, and a little slack so a check that runs a few hours late still sends
pub const EVERY: i64 = 7 * 86_400 - 3 * 3600;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    pub webhook_sealed: Option<String>,
    /// the end of the webhook address, to show which one is saved
    pub hint: String,
    pub on: bool,
    pub saved_at: i64,
    pub last_sent_at: Option<i64>,
    /// "sent" or what went wrong, in words
    pub last_result: Option<String>,
    pub last_ok: bool,
}

/// slack incoming webhooks only. debug builds also take a local address, so a local
/// receiver can stand in for slack while testing
pub fn check_webhook(url: &str) -> Result<String> {
    let url = url.trim();
    let ok = url.starts_with("https://hooks.slack.com/services/") || (cfg!(debug_assertions) && url.starts_with("http://127.0.0.1:"));
    if !ok {
        bail!("Use a Slack incoming webhook. It starts with https://hooks.slack.com/services/");
    }
    if url.len() > 300 || url.chars().any(|c| c.is_whitespace()) {
        bail!("That webhook address does not look complete. Copy it again from Slack.");
    }
    Ok(url.to_string())
}

pub fn hint(url: &str) -> String {
    let tail: String = url.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("hooks.slack.com/…{tail}")
}

fn usd(cents: i64) -> String {
    let d = (cents as f64 / 100.0).round() as i64;
    let s = d.abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    format!("{}${out}", if d < 0 { "-" } else { "" })
}

/// what the message says, as plain parts: the page draws the preview from these and
/// slack gets the same parts as blocks, so the preview is the message
#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub title: String,
    pub level: String,
    pub headline: String,
    pub detail: String,
    pub figures: Vec<(String, String)>,
    pub losing: Vec<(String, String)>,
    pub more_losing: usize,
    pub link: String,
}

pub fn message(a: &Analysis, business: &str, link: &str) -> Message {
    let mut losing: Vec<_> = a.customers.iter().filter(|c| c.loss).collect();
    losing.sort_by_key(|c| c.margin_cents);
    let top: Vec<_> = losing
        .iter()
        .take(3)
        .map(|c| (c.name.clone(), format!("pays {}, costs {}", usd(c.billed_cents), usd(c.cost_cents))))
        .collect();
    let t = &a.totals;
    Message {
        title: format!("Weekly margin for {business}"),
        level: a.alarm.level.clone(),
        headline: a.alarm.headline.clone(),
        detail: a.alarm.detail.clone(),
        figures: vec![
            ("Gross margin, 90 days".into(), format!("{:.1}%", t.margin_pct)),
            ("Losing money".into(), format!("{} of {}", t.loss_customers, t.customers)),
            ("Leak a month".into(), usd(a.alarm.leak_per_month_cents)),
            ("Failed payments".into(), t.failed_payments.to_string()),
        ],
        more_losing: losing.len().saturating_sub(top.len()),
        losing: top,
        link: link.to_string(),
    }
}

/// slack block kit, with plain text as the fallback for notifications
pub fn slack_body(m: &Message) -> Value {
    let mut blocks = vec![
        json!({"type": "header", "text": {"type": "plain_text", "text": m.title}}),
        json!({"type": "section", "text": {"type": "mrkdwn", "text": format!("*{}*\n{}", m.headline, m.detail)}}),
        json!({"type": "section", "fields": m.figures.iter().map(|(k, v)| json!({"type": "mrkdwn", "text": format!("{k}\n*{v}*")})).collect::<Vec<_>>()}),
    ];
    if !m.losing.is_empty() {
        let mut list = m.losing.iter().map(|(n, d)| format!("• {n}: {d}")).collect::<Vec<_>>().join("\n");
        if m.more_losing > 0 {
            list.push_str(&format!("\n{} more in pricelab", m.more_losing));
        }
        blocks.push(json!({"type": "section", "text": {"type": "mrkdwn", "text": format!("*Costs more than they pay*\n{list}")}}));
    }
    blocks.push(json!({"type": "actions", "elements": [{"type": "button", "text": {"type": "plain_text", "text": "Open pricelab"}, "url": m.link}]}));
    json!({"text": format!("{}: {}", m.title, m.headline), "blocks": blocks})
}

/// post to the webhook; slack answers "ok" or a short error word
pub async fn send(url: &str, body: &Value) -> Result<()> {
    let res = reqwest::Client::new().post(url).timeout(std::time::Duration::from_secs(10)).json(body).send().await?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if status.is_success() {
        return Ok(());
    }
    let why = match text.trim() {
        "no_service" | "no_team" | "team_disabled" => "Slack does not know this webhook. It may have been removed. Make a new one in Slack.",
        "invalid_token" | "action_prohibited" => "Slack refused this webhook. Make a new one in Slack.",
        "channel_not_found" | "channel_is_archived" => "The channel for this webhook is gone or archived.",
        "invalid_payload" => "Slack could not read the message.",
        _ => "",
    };
    if why.is_empty() {
        bail!("Slack answered {status}: {}", text.chars().take(80).collect::<String>())
    }
    bail!("{why}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slack_webhooks_are_taken() {
        assert!(check_webhook("https://hooks.slack.com/services/T0/B0/xyz").is_ok());
        assert!(check_webhook("https://evil.example/services/x").is_err());
        assert!(check_webhook("http://169.254.169.254/latest/meta-data").is_err());
        assert!(check_webhook("https://hooks.slack.com.evil.example/services/x").is_err());
    }
}
