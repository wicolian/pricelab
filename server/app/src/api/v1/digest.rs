//! the weekly margin digest, behind the `digest_decision` flag.
//!
//! once a week (the weekday and hour the workspace picks, UTC) pricelab sends a short note:
//! the loss a month, the worst customer, how many lose money, and the one next step.
//! destinations are a Slack incoming webhook and an email address. on this build both go
//! ONLY to this machine (a local catcher): a Slack url must be http(s) on localhost or
//! 127.0.0.1, and email goes through the SMTP server in PRICELAB_SMTP_URL, which must also
//! be on this machine. a real Slack workspace or inbox is refused with destination_not_allowed.

use super::super::{App, Ws};
use super::error::{Code, V1Error};
use super::{Ctx, Out, ReadScope, WriteScope, audit, need_flag, need_writable};
use crate::platform::flags::Flag;
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use utoipa::ToSchema;

const STORE: &str = "v1_digest";

#[derive(Serialize, Deserialize, Clone, ToSchema, Default, Debug, PartialEq)]
pub struct DigestSettings {
    pub enabled: bool,
    /// a Slack incoming webhook url; on this build only a local catcher (http://127.0.0.1:...)
    pub slack_webhook_url: Option<String>,
    /// an email address; sent through PRICELAB_SMTP_URL, a local SMTP catcher
    pub email_to: Option<String>,
    /// 1 Monday to 7 Sunday (UTC). 1 when left out
    pub weekday: Option<u8>,
    /// 0 to 23 (UTC). 8 when left out
    pub hour: Option<u8>,
    /// when the last digest went out (unix seconds); set by pricelab
    #[serde(default)]
    pub last_sent_at: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct DigestPreview {
    pub subject: String,
    pub text: String,
}

#[derive(Serialize, ToSchema)]
pub struct SendResult {
    /// slack or email
    pub destination: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Serialize, ToSchema)]
pub struct TestOut {
    pub preview: DigestPreview,
    pub sent: Vec<SendResult>,
}

fn load(ws: &Ws) -> Result<DigestSettings, V1Error> {
    Ok(ws.db.get::<DigestSettings>(STORE)?.unwrap_or_default())
}

fn bad_dest(m: impl Into<String>) -> V1Error {
    V1Error::new(StatusCode::BAD_REQUEST, Code::DestinationNotAllowed, m)
}

fn is_local_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']);
    h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// only a catcher on this machine, never a real Slack workspace
pub fn check_slack(url: &str) -> Result<reqwest::Url, V1Error> {
    let u = reqwest::Url::parse(url.trim()).map_err(|_| bad_dest("The Slack url is not a url"))?;
    if !matches!(u.scheme(), "http" | "https") || !u.host_str().is_some_and(is_local_host) {
        return Err(bad_dest("On this build the digest goes only to a test catcher on this machine (http://127.0.0.1:PORT/...). Real Slack workspaces come later"));
    }
    Ok(u)
}

/// An operator names the exact HTTP catcher sockets. The public URL is unrelated.
fn slack_socket(url: &reqwest::Url, allowlist: &str) -> Result<std::net::SocketAddr, V1Error> {
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    let port = url.port_or_known_default().unwrap_or(0);
    allowlist.split(',').filter_map(|entry| entry.trim().parse::<std::net::SocketAddr>().ok())
        .find(|addr| addr.ip().is_loopback() && addr.port() == port
              && (host == "localhost" || host.parse::<std::net::IpAddr>().ok() == Some(addr.ip())))
        .ok_or_else(|| bad_dest("The operator must allow this local Slack catcher in PRICELAB_LOCAL_CATCHERS"))
}

fn allowed_slack(url: &str) -> Result<(reqwest::Url, std::net::SocketAddr), V1Error> {
    let url = check_slack(url)?;
    let address = slack_socket(&url, &std::env::var("PRICELAB_LOCAL_CATCHERS").unwrap_or_default())?;
    Ok((url, address))
}

/// the SMTP catcher from PRICELAB_SMTP_URL (smtp://127.0.0.1:1025), only on this machine
pub fn smtp_target() -> Result<(String, u16), V1Error> {
    let raw = std::env::var("PRICELAB_SMTP_URL").map_err(|_| bad_dest("Email needs PRICELAB_SMTP_URL, a local SMTP catcher such as smtp://127.0.0.1:1025"))?;
    let u = reqwest::Url::parse(raw.trim()).map_err(|_| bad_dest("PRICELAB_SMTP_URL is not a url"))?;
    let host = u.host_str().unwrap_or_default().to_string();
    if u.scheme() != "smtp" || !is_local_host(&host) {
        return Err(bad_dest("PRICELAB_SMTP_URL must be smtp:// on this machine: the digest goes only to a test catcher"));
    }
    Ok((host.trim_matches(['[', ']']).to_string(), u.port().unwrap_or(25)))
}

fn check_email(addr: &str) -> Result<(), V1Error> {
    let a = addr.trim();
    let ok = a.len() <= 254 && !a.contains(['\r', '\n', '<', '>', ' ', ',']) && a.split_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.'));
    if ok { Ok(()) } else { Err(V1Error::bad("That is not an email address")) }
}

fn usd(cents: i64) -> String {
    let neg = cents < 0;
    let c = cents.unsigned_abs();
    let whole = (c / 100).to_string();
    let mut grouped = String::new();
    for (i, ch) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    format!("{}${grouped}.{:02}", if neg { "-" } else { "" }, c % 100)
}

/// the digest's words, from the same answer as GET /v1/margin
pub fn compose(ws: &Ws, demo: bool) -> Result<DigestPreview, V1Error> {
    let m = super::see::margin_out(ws, demo)?;
    let mut lines = vec![];
    let subject = if m.customers_losing_money == 0 {
        lines.push(format!("No customer loses money this week. Gross margin {:.1}% on {} customers.", m.gross_margin_pct, m.customers));
        "pricelab: no customer loses money this week".to_string()
    } else {
        lines.push(format!("{} of {} customers cost more in AI than they paid. Together they lose {} a month.", m.customers_losing_money, m.customers, usd(m.loss_per_month_cents)));
        if let Some(w) = &m.worst_customer {
            lines.push(format!("Worst: {} ({}), losing {} a month, margin {:.1}%.", w.name, w.plan, usd(w.loss_per_month_cents), w.margin_pct));
        }
        format!("pricelab: you lose {} a month on {} customers", usd(m.loss_per_month_cents), m.customers_losing_money)
    };
    lines.push(format!("Gross margin {:.1}%. Billed {}, AI cost {}, {}.", m.gross_margin_pct, usd(m.billed_cents), usd(m.ai_cost_cents), m.meta.window));
    if let Some(c) = &m.meta.coverage {
        lines.push(format!("AI cost matched to a customer: {:.1}% exactly, {:.1}% by name, {:.1}% split by usage, {:.1}% not matched.", c.matched_exactly_pct, c.matched_by_name_pct, c.split_by_usage_pct, c.not_matched_pct));
    }
    lines.push(format!("Next: {}", m.next));
    if m.meta.demo_data {
        lines.push("This is the made-up demo data.".into());
    }
    Ok(DigestPreview { subject, text: lines.join("\n") })
}

async fn send_slack(url: &str, p: &DigestPreview) -> SendResult {
    let r = async {
        let (url, addr) = allowed_slack(url).map_err(|e| e.message)?;
        let pin = (url.host_str() == Some("localhost")).then_some(("localhost", addr));
        let client = super::webhooks::pinned_client(pin).map_err(|_| "could not make the http client".to_string())?;
        let reply = client.post(url).json(&json!({"text": format!("*{}*\n{}", p.subject, p.text)}))
            .send().await.map_err(|_| "could not reach the catcher".to_string())?;
        let status = format!("the catcher answered {}", reply.status().as_u16());
        if reply.status().is_success() { Ok(status) } else { Err(status) }
    }.await;
    SendResult { destination: "slack".into(), ok: r.is_ok(), detail: r.unwrap_or_else(|e| e) }
}

async fn smtp_line(r: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> Result<String, String> {
    // a reply may span lines: "250-..." continues, "250 ..." ends
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).await.map_err(|e| format!("smtp read: {e}"))?;
        if n == 0 {
            return Err("the SMTP catcher closed the connection".into());
        }
        if line.as_bytes().get(3) != Some(&b'-') {
            return Ok(line);
        }
    }
}

/// a minimal SMTP client, enough for a local catcher (no TLS, no auth)
async fn smtp_send(host: &str, port: u16, to: &str, p: &DigestPreview) -> Result<(), String> {
    let ip = if host == "localhost" { std::net::Ipv4Addr::LOCALHOST.into() } else {
        host.parse::<std::net::IpAddr>().map_err(|_| "invalid SMTP catcher address".to_string())?
    };
    let addr = std::net::SocketAddr::new(ip, port);
    let stream = tokio::time::timeout(std::time::Duration::from_secs(5), tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| "the SMTP catcher did not answer in 5 seconds".to_string())?
        .map_err(|_| "could not reach the SMTP catcher".to_string())?;
    let (rd, mut wr) = stream.into_split();
    let mut rd = BufReader::new(rd);
    let expect = |line: &str, code: &str| if line.starts_with(code) { Ok(()) } else { Err(format!("the SMTP catcher said: {}", line.trim())) };
    expect(&smtp_line(&mut rd).await?, "220")?;
    let body: String = p.text.lines().map(|l| if l.starts_with('.') { format!(".{l}\r\n") } else { format!("{l}\r\n") }).collect();
    let date = chrono::Utc::now().to_rfc2822();
    let steps: [(String, &str); 5] = [
        ("HELO pricelab\r\n".into(), "250"),
        ("MAIL FROM:<digest@pricelab.invalid>\r\n".into(), "250"),
        (format!("RCPT TO:<{to}>\r\n"), "250"),
        ("DATA\r\n".into(), "354"),
        (format!("From: pricelab <digest@pricelab.invalid>\r\nTo: <{to}>\r\nSubject: {}\r\nDate: {date}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}.\r\n", p.subject), "250"),
    ];
    for (cmd, code) in steps {
        wr.write_all(cmd.as_bytes()).await.map_err(|e| format!("smtp write: {e}"))?;
        expect(&smtp_line(&mut rd).await?, code)?;
    }
    let _ = wr.write_all(b"QUIT\r\n").await;
    Ok(())
}

async fn send_email(to: &str, p: &DigestPreview) -> SendResult {
    let r = match smtp_target() {
        Err(e) => Err(e.message),
        Ok((host, port)) => smtp_send(&host, port, to.trim(), p).await.map(|()| format!("handed to the SMTP catcher at {host}:{port}")),
    };
    SendResult { destination: "email".into(), ok: r.is_ok(), detail: r.unwrap_or_else(|e| e) }
}

async fn send_all(s: &DigestSettings, p: &DigestPreview) -> Vec<SendResult> {
    let mut out = vec![];
    if let Some(u) = s.slack_webhook_url.as_deref().filter(|u| !u.trim().is_empty()) {
        out.push(send_slack(u, p).await);
    }
    if let Some(e) = s.email_to.as_deref().filter(|e| !e.trim().is_empty()) {
        out.push(send_email(e, p).await);
    }
    out
}

/// the digest settings
#[utoipa::path(get, path = "/v1/digest", tag = "digest", responses((status = 200, body = DigestSettings)), security(("api_key" = ["read"])))]
pub async fn settings(State(app): State<App>, c: Ctx<ReadScope>) -> Out<DigestSettings> {
    need_flag(&app, &c.ws, Flag::DigestDecision).await?;
    Ok(Json(load(&c.ws)?))
}

/// save the digest settings. destinations must be test catchers on this machine
#[utoipa::path(put, path = "/v1/digest", tag = "digest", request_body = DigestSettings,
    params(("Idempotency-Key" = Option<String>, Header, description = "same key and body give the same answer")),
    responses((status = 200, body = DigestSettings), (status = 400, description = "destination_not_allowed or bad_request", body = super::error::ErrorBody)),
    security(("api_key" = ["write"])))]
pub async fn save(State(app): State<App>, c: Ctx<WriteScope>, Json(mut s): Json<DigestSettings>) -> Out<DigestSettings> {
    need_flag(&app, &c.ws, Flag::DigestDecision).await?;
    need_writable(c.demo, "change the digest")?;
    if let Some(u) = s.slack_webhook_url.as_deref().filter(|u| !u.trim().is_empty()) {
        allowed_slack(u)?;
    }
    if let Some(e) = s.email_to.as_deref().filter(|e| !e.trim().is_empty()) {
        check_email(e)?;
        smtp_target()?;
    }
    if s.weekday.is_some_and(|d| !(1..=7).contains(&d)) || s.hour.is_some_and(|h| h > 23) {
        return Err(V1Error::bad("weekday is 1 to 7 and hour is 0 to 23 (UTC)"));
    }
    s.last_sent_at = load(&c.ws)?.last_sent_at;
    c.ws.db.put(STORE, &s)?;
    audit(&app, &c.ws, &c.who, "digest.changed", "digest", &c.ws.id, json!({"enabled": s.enabled, "slack": s.slack_webhook_url.is_some(), "email": s.email_to.is_some()})).await;
    Ok(Json(s))
}

/// the digest as it would go out now
#[utoipa::path(get, path = "/v1/digest/preview", tag = "digest", responses((status = 200, body = DigestPreview)), security(("api_key" = ["read"])))]
pub async fn preview(State(app): State<App>, c: Ctx<ReadScope>) -> Out<DigestPreview> {
    need_flag(&app, &c.ws, Flag::DigestDecision).await?;
    Ok(Json(compose(&c.ws, c.demo)?))
}

/// send the digest now to the saved destinations (test catchers only)
#[utoipa::path(post, path = "/v1/digest/test", tag = "digest", responses((status = 200, body = TestOut)), security(("api_key" = ["write"])))]
pub async fn test_send(State(app): State<App>, c: Ctx<WriteScope>) -> Out<TestOut> {
    need_flag(&app, &c.ws, Flag::DigestDecision).await?;
    let s = load(&c.ws)?;
    if s.slack_webhook_url.is_none() && s.email_to.is_none() {
        return Err(V1Error::conflict("No destination saved. PUT /v1/digest with a slack_webhook_url or email_to first"));
    }
    let p = compose(&c.ws, c.demo)?;
    let sent = send_all(&s, &p).await;
    audit(&app, &c.ws, &c.who, "digest.test_sent", "digest", &c.ws.id, json!({"sent": sent.iter().filter(|r| r.ok).count()})).await;
    Ok(Json(TestOut { preview: p, sent }))
}

/// is this workspace's digest due now? the picked weekday and hour, at most once in 6 days
pub fn due(s: &DigestSettings, now: chrono::DateTime<chrono::Utc>) -> bool {
    use chrono::{Datelike, Timelike};
    s.enabled
        && now.weekday().number_from_monday() == u32::from(s.weekday.unwrap_or(1))
        && now.hour() == u32::from(s.hour.unwrap_or(8))
        && s.last_sent_at.is_none_or(|t| now.timestamp() - t > 6 * 86_400)
}

async fn run_once(app: &App) {
    let all: Vec<Arc<Ws>> = app.workspaces.read().map(|m| m.values().cloned().collect()).unwrap_or_default();
    let now = chrono::Utc::now();
    for ws in all {
        let Ok(mut s) = load(&ws) else { continue };
        if !due(&s, now) || !app.gov.flag_on(Flag::DigestDecision, &ws.id).await {
            continue;
        }
        let demo = super::super::is_demo(app, &ws);
        let Ok(p) = compose(&ws, demo) else { continue };
        let sent = send_all(&s, &p).await;
        s.last_sent_at = Some(now.timestamp());
        let _ = ws.db.put(STORE, &s);
        tracing::info!(target: "pricelab::digest", workspace = %ws.id, ok = sent.iter().filter(|r| r.ok).count(), "weekly digest sent");
    }
}

/// checks every 10 minutes for a digest that is due
pub fn spawn(app: App) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
            run_once(&app).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_goes_only_to_a_catcher_on_this_machine() {
        assert!(check_slack("http://127.0.0.1:9911/slack").is_ok());
        assert!(check_slack("http://localhost:9911/slack").is_ok());
        for bad in ["https://hooks.slack.com/services/T000/B000/XXXX", "http://10.0.0.2/x", "not a url", "ftp://127.0.0.1/x"] {
            assert_eq!(check_slack(bad).err().map(|e| e.code), Some(Code::DestinationNotAllowed), "{bad}");
        }
    }

    #[test]
    fn a_digest_is_due_once_a_week_at_the_picked_hour() {
        let monday_8 = chrono::DateTime::parse_from_rfc3339("2026-12-07T08:30:00Z").unwrap().with_timezone(&chrono::Utc);
        let s = DigestSettings { enabled: true, ..Default::default() };
        assert!(due(&s, monday_8));
        assert!(!due(&DigestSettings { enabled: false, ..s.clone() }, monday_8));
        assert!(!due(&DigestSettings { hour: Some(9), ..s.clone() }, monday_8));
        assert!(!due(&DigestSettings { last_sent_at: Some(monday_8.timestamp() - 600), ..s.clone() }, monday_8), "already sent this hour");
        assert!(due(&DigestSettings { last_sent_at: Some(monday_8.timestamp() - 7 * 86_400), ..s }, monday_8));
    }

    #[test]
    fn money_reads_with_commas_and_cents() {
        assert_eq!(usd(221_714), "$2,217.14");
        assert_eq!(usd(5), "$0.05");
        assert_eq!(usd(-123_456_789), "-$1,234,567.89");
    }
}
