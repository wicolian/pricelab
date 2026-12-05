// SPDX-License-Identifier: Apache-2.0
//! AUDR (Agent Usage Detail Record, https://openaudr.dev) as a cost source.
//! one record is one metered ai operation. this checks each record and reduces
//! it to what pricelab stores; the sink (the server's database) deduplicates on
//! record_id, applies corrections, and merges records from several emitters
//! that share (run.run_id, run.span_id) so one operation is counted once.

use crate::sources::Provider;
use serde_json::Value;

/// one record, checked and reduced to what pricelab stores
#[derive(Debug, Clone, PartialEq)]
pub struct AudrRec {
    pub record_id: String,
    pub corrects: Option<String>,
    pub component: String,
    /// (run_id, span_id), encoded so two different pairs never collide
    pub merge_key: String,
    pub run_id: String,
    /// run.outcome, sent only by the harness when a run ends
    pub outcome: Option<String>,
    pub customer: String,
    pub feature: String,
    pub model: String,
    pub billing_source: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub token_counts_reported: bool,
    /// the asserted cost in millionths of a usd. none when the record has no
    /// cost block or its cost is not in usd: pricelab has no token price table
    pub cost_micros: Option<i64>,
    pub ts: i64,
}

/// what to do with one parsed record
#[derive(Debug)]
pub enum Parsed {
    Keep(AudrRec),
    /// valid, but the spec says a sink must not rate it
    Ignore {
        record_id: String,
        reason: String,
    },
}

/// the body may be one record, a json array of records, or ndjson
pub fn split_body(body: &str) -> Result<Vec<Value>, String> {
    let t = body.trim();
    if t.is_empty() {
        return Err("Send one AUDR record, a JSON array of records, or NDJSON".into());
    }
    if let Ok(v) = serde_json::from_str::<Value>(t) {
        return match v {
            Value::Array(a) => Ok(a),
            Value::Object(_) => Ok(vec![v]),
            _ => Err("Send one AUDR record, a JSON array of records, or NDJSON".into()),
        };
    }
    t.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            serde_json::from_str(l).map_err(|e| format!("line {}: not valid JSON: {e}", i + 1))
        })
        .collect()
}

fn s<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    path.split('.')
        .try_fold(v, |v, k| v.get(k))
        .and_then(Value::as_str)
}

fn need<'a>(v: &'a Value, path: &str, min: usize, max: usize) -> Result<&'a str, String> {
    match s(v, path) {
        Some(x) if (min..=max).contains(&x.chars().count()) => Ok(x),
        Some(_) => Err(format!("{path} must be {min} to {max} characters")),
        None => Err(format!("{path} is required and must be a string")),
    }
}

fn count(v: &Value, path: &str) -> Result<i64, String> {
    match path.split('.').try_fold(v, |v, k| v.get(k)) {
        None | Some(Value::Null) => Ok(0),
        Some(n) => n
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| format!("{path} must be a whole number, 0 or more")),
    }
}

pub fn valid_billing_source(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// the billing source an id names: AUDR's other spellings of a built-in provider
/// become its id, any other id stays as it is. the one alias map, also used when
/// a cost source registers, so one charge never counts under two ids
pub fn canonical_billing_source(id: &str) -> &str {
    match id {
        "gateway" | "vercel-ai-gateway" => Provider::VercelAiGateway.id(),
        id => id,
    }
}

fn billing_source<'a>(v: &'a Value, component: &str) -> &'a str {
    let source = if component == "router" {
        s(v, "emitter.name").and_then(|name| name.rsplit('/').next()).filter(|id| valid_billing_source(id))
    } else {
        None
    };
    source.or_else(|| s(v, "resource.provider").filter(|id| valid_billing_source(id))).map_or("", canonical_billing_source)
}

/// check one record against the parts of the AUDR 1.x schema pricelab relies on
pub fn parse(v: &Value, now: i64) -> Result<Parsed, String> {
    if !v.is_object() {
        return Err("a record must be a JSON object".into());
    }
    let version = need(v, "spec_version", 1, 32)?;
    let mut parts = version.split('.');
    let ok = parts.next() == Some("1")
        && parts.clone().count() == 2
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if !ok {
        return Err(format!(
            "spec_version {version} is not supported: pricelab reads AUDR 1.x"
        ));
    }
    let record_id = need(v, "record_id", 8, 64)?.to_string();
    let component = need(v, "emitter.component", 1, 16)?;
    if !["harness", "router", "provider"].contains(&component) {
        return Err("emitter.component must be harness, router or provider".into());
    }
    let corrects = match v.get("corrects") {
        None | Some(Value::Null) => None,
        Some(_) => Some(need(v, "corrects", 8, 64)?.to_string()),
    };
    let when = need(v, "timing.event_time", 1, 64)?;
    let ts = chrono::DateTime::parse_from_rfc3339(when)
        .map_err(|_| {
            "timing.event_time must be an RFC 3339 time, for example 2026-12-05T09:00:00.000Z"
                .to_string()
        })?
        .timestamp();
    if ts <= now - 400 * 86_400 || ts >= now + 86_400 {
        return Err("timing.event_time must be within the last 400 days".into());
    }
    let model = need(v, "resource.name", 1, 200)?.to_string();
    let operation = need(v, "resource.operation", 1, 32)?;
    let kind = need(v, "resource.type", 1, 16)?;
    let is_model = match operation {
        "generation" | "embedding" | "reranking" => true,
        "tool_execution" | "retrieval" => false,
        _ => return Err("resource.operation must be generation, embedding, reranking, tool_execution or retrieval".into()),
    };
    if kind != if is_model { "model" } else { "tool" } {
        return Err(format!(
            "resource.type must be {} when resource.operation is {operation}",
            if is_model { "model" } else { "tool" }
        ));
    }
    let run_id = need(v, "run.run_id", 8, 64)?;
    let span_id = need(v, "run.span_id", 1, 128)?;
    let outcome = match v.get("run").and_then(|r| r.get("outcome")) {
        None | Some(Value::Null) => None,
        Some(o) => match o.as_str() {
            Some(o @ ("resolved" | "escalated" | "abandoned" | "failed")) => Some(o.to_string()),
            _ => return Err("run.outcome must be resolved, escalated, abandoned or failed".into()),
        },
    };
    let block = if is_model { "llm" } else { "tool" };
    let other = if is_model { "tool" } else { "llm" };
    if !v
        .get("usage")
        .and_then(|u| u.get(block))
        .is_some_and(|b| b.as_object().is_some_and(|o| !o.is_empty()))
    {
        return Err(format!(
            "usage.{block} is required and must not be empty for {operation}"
        ));
    }
    if v.get("usage").and_then(|u| u.get(other)).is_some() {
        return Err(format!("usage.{other} is not allowed for {operation}"));
    }
    let (input_tokens, output_tokens) = if is_model {
        let i = count(v, "usage.llm.input_tokens")?
            + count(v, "usage.llm.cache_read_tokens")?
            + count(v, "usage.llm.cache_write_tokens")?;
        let o = count(v, "usage.llm.output_tokens")? + count(v, "usage.llm.reasoning_tokens")?;
        (i, o)
    } else {
        (0, 0)
    };
    let token_counts_reported = is_model && [
        "input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens", "reasoning_tokens",
    ].iter().any(|key| v["usage"]["llm"].get(key).is_some_and(|count| !count.is_null()));
    let cost_micros = match v.get("cost") {
        None | Some(Value::Null) => None,
        Some(c) => {
            let total = c
                .get("total_cost")
                .and_then(Value::as_f64)
                .filter(|t| *t >= 0.0)
                .ok_or("cost.total_cost is required and must be a number, 0 or more")?;
            let currency = need(v, "cost.currency", 3, 3)?;
            if !currency.bytes().all(|b| b.is_ascii_uppercase()) {
                return Err(
                    "cost.currency must be an ISO 4217 code in capitals, for example USD".into(),
                );
            }
            if currency == "USD" {
                let micros = (total * 1_000_000.0).round();
                if micros > 100_000_000.0 {
                    return Err("cost.total_cost is over 100 USD for one operation".into());
                }
                Some(micros as i64)
            } else {
                None
            }
        }
    };
    // a record without an environment must not be rated
    let Some(env) = v.get("attribution").and_then(|a| a.get("environment")) else {
        return Ok(Parsed::Ignore {
            record_id,
            reason: "attribution.environment is missing, so the spec says not to rate it".into(),
        });
    };
    let env = env.as_str().unwrap_or("");
    if !["production", "staging", "development", "test", "evaluation"].contains(&env) {
        return Err(
            "attribution.environment must be production, staging, development, test or evaluation"
                .into(),
        );
    }
    let customer = match s(v, "attribution.account_id") {
        Some(a) if !a.is_empty() && a.len() <= 200 => a.to_string(),
        Some(_) => return Err("attribution.account_id must be 1 to 200 characters".into()),
        None if env == "production" => {
            return Err("attribution.account_id is required for production records".into());
        }
        None => {
            return Ok(Parsed::Ignore {
                record_id,
                reason: format!(
                    "{env} record with no attribution.account_id, so no customer to charge it to"
                ),
            });
        }
    };
    let feature = s(v, "attribution.feature_id")
        .or_else(|| s(v, "attribution.labels.feature"))
        .filter(|f| !f.is_empty() && f.len() <= 200)
        .unwrap_or(operation)
        .to_string();
    Ok(Parsed::Keep(AudrRec {
        record_id,
        corrects,
        component: component.to_string(),
        merge_key: format!("{}:{run_id}:{span_id}", run_id.len()),
        run_id: run_id.to_string(),
        outcome,
        customer,
        feature,
        model,
        billing_source: billing_source(v, component).to_string(),
        input_tokens,
        output_tokens,
        token_counts_reported,
        cost_micros,
        ts,
    }))
}
