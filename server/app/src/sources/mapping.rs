//! matching cost to customers is pricelab_core::sources::mapping; here the
//! optional step that asks the person's own llm about what is left unmatched.

use super::{DimKind, Suggestion, Unmatched};
use crate::sync::Customer;
use anyhow::{anyhow, Result};
pub use pricelab_core::sources::mapping::*;
use serde_json::{json, Value};

/// ask the model which customer an unmatched key, project or workspace belongs
/// to. only names and ids go out (no emails, no money), to the person's own llm
/// provider. every answer is checked against real ids; anything else is dropped.
pub async fn suggest(owner: &str, base_url: &str, model: &str, key: &str, unmatched: &[Unmatched], customers: &[Customer]) -> Result<Vec<Suggestion>> {
    let open: Vec<&Unmatched> = unmatched.iter().filter(|u| u.kind.is_some_and(|k| k != DimKind::User) && !u.id.is_empty()).take(40).collect();
    if open.is_empty() || customers.is_empty() {
        return Ok(vec![]);
    }
    let resources: Vec<Value> = open
        .iter()
        .enumerate()
        .map(|(i, u)| json!({"ref": i, "provider": u.provider.name(), "kind": u.kind.map(|k| k.label()), "name": u.name, "id": u.id}))
        .collect();
    let custs: Vec<Value> = customers.iter().take(500).map(|c| json!({"id": c.id, "name": c.name})).collect();
    let system = "you match ai provider api keys, projects and workspaces to the customer they serve. \
        answer only when the name makes the customer clear. a key named for an environment, a feature or a team \
        (prod, staging, voice, backend) is shared: leave it out. never guess between two similar customers. \
        the reason is one short plain sentence.";
    let schema = json!({
        "type": "object", "additionalProperties": false, "required": ["matches"],
        "properties": {"matches": {"type": "array", "items": {
            "type": "object", "additionalProperties": false, "required": ["ref", "customer", "reason"],
            "properties": {"ref": {"type": "integer"}, "customer": {"type": "string"}, "reason": {"type": "string"}}
        }}}
    });
    let mut body = json!({
        "model": model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": json!({"resources": resources, "customers": custs}).to_string()}],
        "response_format": {"type": "json_schema", "json_schema": {"name": "mapping", "strict": true, "schema": schema}},
    });
    if base_url.contains("api.openai.com") {
        body["reasoning_effort"] = json!("low");
    }
    let started = std::time::Instant::now();
    let res = reqwest::Client::new()
        .post(format!("{}/chat/completions", base_url.trim_end_matches('/')))
        .bearer_auth(key)
        .timeout(std::time::Duration::from_secs(90))
        .json(&body)
        .send()
        .await?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    crate::activity::record(
        owner,
        "ai",
        "POST",
        &format!("{model} /chat/completions mapping"),
        "suggest which customer an unmatched key or project belongs to",
        status.as_u16(),
        started.elapsed().as_millis() as u64,
        v["id"].as_str().map(String::from),
    );
    if !status.is_success() {
        return Err(anyhow!("LLM {}: {}", status.as_u16(), v["error"]["message"].as_str().unwrap_or("error")));
    }
    let content = v["choices"][0]["message"]["content"].as_str().ok_or_else(|| anyhow!("LLM returned no content"))?;
    let parsed: Value = serde_json::from_str(content)?;
    Ok(validate_suggestions(&parsed, &open, customers))
}
