//! one way to call the model: an openai compatible chat completion with a json
//! schema, streamed. the text arrives in pieces; after each piece the half
//! written json is closed off and parsed, so the screen can show what the model
//! has written so far. every call is logged under the hood.

use crate::config::Config;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub struct Call<'a> {
    pub ws: &'a str,
    pub cfg: &'a Config,
    pub key: &'a str,
    /// what the call is for, in plain words, for the activity log
    pub purpose: &'a str,
    pub system: &'a str,
    pub user: String,
    pub schema_name: &'a str,
    pub schema: Value,
}

/// stream the answer; `on_partial` gets the json written so far (closed off), at most every 50ms
pub async fn stream_json(c: Call<'_>, mut on_partial: impl FnMut(&Value)) -> Result<Value> {
    let mut body = json!({
        "model": c.cfg.llm_model,
        "stream": true,
        "messages": [{"role": "system", "content": c.system}, {"role": "user", "content": c.user}],
        "response_format": {"type": "json_schema", "json_schema": {"name": c.schema_name, "strict": true, "schema": c.schema}},
    });
    if c.cfg.llm_base_url.contains("api.openai.com") {
        body["reasoning_effort"] = json!("low");
    }
    let started = Instant::now();
    let label = format!("{} /chat/completions", c.cfg.llm_model);
    let res = reqwest::Client::new()
        .post(format!("{}/chat/completions", c.cfg.llm_base_url.trim_end_matches('/')))
        .bearer_auth(c.key)
        .timeout(Duration::from_secs(120))
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow!("Could not reach the model: {}", e.without_url()))?;
    let status = res.status();
    if !status.is_success() {
        let v: Value = res.json().await.unwrap_or_default();
        crate::activity::record(c.ws, "ai", "POST", &label, c.purpose, status.as_u16(), started.elapsed().as_millis() as u64, None);
        bail!("LLM {}: {}", status.as_u16(), v["error"]["message"].as_str().unwrap_or("error"));
    }
    let mut res = res;
    let mut buf = String::new();
    let mut text = String::new();
    let mut id: Option<String> = None;
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut finished = false;
    let result: Result<()> = async {
        while let Some(chunk) = res.chunk().await.map_err(|e| anyhow!("The model stopped sending: {}", e.without_url()))? {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(nl) = buf.find('\n') {
                let line = buf[..nl].trim().to_string();
                buf.drain(..=nl);
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data == "[DONE]" {
                    finished = true;
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
                if let Some(e) = v["error"]["message"].as_str() {
                    bail!("The model stopped: {e}");
                }
                if id.is_none() {
                    id = v["id"].as_str().map(String::from);
                }
                let d = &v["choices"][0]["delta"];
                if let Some(r) = d["refusal"].as_str().filter(|r| !r.is_empty()) {
                    bail!("The model declined: {r}");
                }
                if let Some(t) = d["content"].as_str() {
                    text.push_str(t);
                }
                if v["choices"][0]["finish_reason"].as_str() == Some("length") {
                    bail!("The answer was cut off at the length limit");
                }
            }
            if last.elapsed() >= Duration::from_millis(50) {
                if let Some(p) = partial(&text) {
                    on_partial(&p);
                }
                last = Instant::now();
            }
        }
        Ok(())
    }
    .await;
    crate::activity::record(c.ws, "ai", "POST", &label, c.purpose, status.as_u16(), started.elapsed().as_millis() as u64, id);
    result?;
    let v: Value = serde_json::from_str(&text).map_err(|_| {
        if finished {
            anyhow!("The model returned an answer pricelab could not read")
        } else {
            anyhow!("The model stopped before it finished")
        }
    })?;
    on_partial(&v);
    Ok(v)
}

/// close off json that is still being written and parse it. a string cut in the
/// middle keeps what arrived; a key or value cut in the middle is dropped.
pub fn partial(s: &str) -> Option<Value> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    // byte offsets where the text so far is a complete prefix: after an opening bracket or before a comma
    let mut cuts: Vec<usize> = vec![];
    let mut stack: Vec<u8> = vec![];
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in s.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' | '[' => {
                stack.push(ch as u8);
                cuts.push(i + 1);
            }
            '}' | ']' => {
                stack.pop();
            }
            ',' => cuts.push(i),
            _ => {}
        }
    }
    let close = |prefix: &str| -> Option<Value> {
        let mut st: Vec<u8> = vec![];
        let mut in_str = false;
        let mut esc = false;
        for ch in prefix.chars() {
            if in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_str = false;
                }
                continue;
            }
            match ch {
                '"' => in_str = true,
                '{' | '[' => st.push(ch as u8),
                '}' | ']' => {
                    st.pop();
                }
                _ => {}
            }
        }
        let mut t = prefix.to_string();
        if in_str {
            if esc {
                t.pop();
            }
            // a half written \u escape can not be parsed; drop it
            if let Some(u) = t.rfind("\\u") {
                if t.len() - u < 6 {
                    t.truncate(u);
                }
            }
            t.push('"');
        }
        let trimmed = t.trim_end();
        if trimmed.ends_with(':') || trimmed.ends_with(',') {
            return None;
        }
        for b in st.iter().rev() {
            t.push(if *b == b'{' { '}' } else { ']' });
        }
        serde_json::from_str(&t).ok()
    };
    if let Some(v) = close(s) {
        return Some(v);
    }
    for &c in cuts.iter().rev().take(4) {
        if let Some(v) = close(&s[..c]) {
            return Some(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_written_json_keeps_the_text_that_arrived() {
        let v = partial(r#"{"recommendation": "Start with cred"#).unwrap();
        assert_eq!(v["recommendation"], "Start with cred");
        let v = partial(r#"{"models": [{"id": "credits", "explain": [{"text": "School costs $899", "sour"#).unwrap();
        assert_eq!(v["models"][0]["explain"][0]["text"], "School costs $899");
        let v = partial(r#"{"a": "x", "b": tr"#).unwrap();
        assert_eq!(v["a"], "x");
        assert!(v.get("b").is_none());
        assert!(partial("").is_none());
    }
}
