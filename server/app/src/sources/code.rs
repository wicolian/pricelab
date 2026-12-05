//! closing the gap in the app's own code: how to tag each ai call with the
//! stripe customer id, and a read-only scan for calls that are not tagged yet.
//! pricelab never edits these files.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Snippet {
    pub stack: String,
    pub title: String,
    pub code: String,
    pub note: String,
}

pub fn snippets() -> Vec<Snippet> {
    let s = |stack: &str, title: &str, code: &str, note: &str| Snippet { stack: stack.into(), title: title.into(), code: code.trim().into(), note: note.into() };
    vec![
        s(
            "vercel_ai_sdk",
            "Vercel AI SDK through the AI Gateway",
            r#"
import { generateText } from "ai";

const { text } = await generateText({
  model: "openai/gpt-6",
  prompt,
  providerOptions: {
    gateway: { user: customer.stripeId, tags: ["feature:chat"] },
  },
});
"#,
            "The gateway reports cost per user. pricelab reads it with group_by=user and matches the Stripe id exactly.",
        ),
        s(
            "openrouter",
            "OpenRouter",
            r#"
const res = await openrouter.chat.completions.create({
  model: "openai/gpt-6",
  messages,
  user: customer.stripeId,
});

// OpenRouter returns the cost of each call. Send it to pricelab:
await fetch(`${PRICELAB_URL}/api/cost-events`, {
  method: "POST",
  headers: { "content-type": "application/json", authorization: `Bearer ${PRICELAB_INGEST_TOKEN}` },
  body: JSON.stringify([{ id: res.id, customer: customer.stripeId, feature: "chat", model: res.model,
    cost_micros: Math.round(res.usage.cost * 1e6), ts: Math.floor(Date.now() / 1000) }]),
});
"#,
            "OpenRouter analytics group by API key, not by user. Either give each customer its own key, or send the cost of each call as above.",
        ),
        s(
            "litellm",
            "LiteLLM proxy",
            r#"
const res = await client.chat.completions.create({
  model: "gpt-6",
  messages,
  user: customer.stripeId, // stored as end_user in the spend logs
});
"#,
            "pricelab reads /spend/logs/v2 and matches end_user to the Stripe id exactly.",
        ),
        s(
            "openai",
            "OpenAI SDK, direct",
            r#"
const res = await openai.responses.create({
  model: "gpt-6",
  input,
  safety_identifier: customer.stripeId,
});

await reportCost(customer.stripeId, "agent_run", res.model, res.usage); // POST /api/cost-events
"#,
            "The OpenAI usage API does not report the end user. Tag the call, and either send cost events or give large customers their own project.",
        ),
        s(
            "anthropic",
            "Anthropic SDK, direct",
            r#"
const msg = await anthropic.messages.create({
  model: "claude-sonnet-5-5",
  max_tokens: 1024,
  messages,
  metadata: { user_id: customer.stripeId },
});

await reportCost(customer.stripeId, "agent_run", msg.model, msg.usage); // POST /api/cost-events
"#,
            "The cost API groups by workspace and key, not by user. Send cost events, or give large customers their own workspace.",
        ),
        s(
            "audr",
            "AUDR records, any stack",
            r#"
// one AUDR record per metered AI operation (https://openaudr.dev)
await fetch(`${PRICELAB_URL}/api/audr`, {
  method: "POST",
  headers: { "content-type": "application/json", authorization: `Bearer ${PRICELAB_INGEST_TOKEN}` },
  body: JSON.stringify({
    spec_version: "1.1.0", record_id: ulid(),
    emitter: { component: "harness", name: "my-app", version: "1.0.0" },
    timing: { event_time: new Date().toISOString() },
    resource: { provider: "anthropic", type: "model", name: msg.model, operation: "generation", modality: "text" },
    run: { run_id: runId, span_id: spanId },
    attribution: { environment: "production", account_id: customer.stripeId, feature_id: "agent_run" },
    usage: { llm: { input_tokens: msg.usage.input_tokens, output_tokens: msg.usage.output_tokens } },
    cost: { total_cost: costUsd, currency: "USD" },
  }),
});
"#,
            "account_id is the Stripe id. A replayed record_id is skipped, and records from several emitters with the same run_id and span_id count once.",
        ),
    ]
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Finding {
    pub file: String,
    pub line: usize,
    pub sdk: String,
    /// true when the call already passes a customer tag nearby
    pub tagged: bool,
    pub text: String,
}

const SKIP_DIRS: [&str; 12] = ["node_modules", ".git", "target", "dist", "build", ".next", ".venv", "venv", "__pycache__", ".turbo", "vendor", "coverage"];
const EXTS: [&str; 9] = ["ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "rb", "go"];

/// (sdk, needle) pairs that mark a model call
const CALLS: [(&str, &str); 12] = [
    ("openai", "chat.completions.create"),
    ("openai", "responses.create"),
    ("anthropic", "messages.create"),
    ("anthropic", "messages.stream"),
    ("vercel_ai_sdk", "generateText("),
    ("vercel_ai_sdk", "streamText("),
    ("vercel_ai_sdk", "generateObject("),
    ("vercel_ai_sdk", "streamObject("),
    ("litellm", "litellm.completion("),
    ("litellm", "litellm.acompletion("),
    ("openrouter", "openrouter.ai/api/v1"),
    ("openai", "ChatCompletion.create("),
];

// a bare "user" string is left out: role: "user" is in nearly every call and says nothing about the customer
const TAGS: [&str; 6] = ["user:", "user=", "safety_identifier", "user_id", "gateway:", "end_user"];

/// walk the folder (read only), at most `max_files` source files
pub fn scan(dir: &Path, max_files: usize) -> Vec<Finding> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    let mut files = 0;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for p in entries {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // never follow links out of the folder
            let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if !SKIP_DIRS.contains(&name) && !name.starts_with('.') {
                    stack.push(p);
                }
                continue;
            }
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !EXTS.contains(&ext) || meta.len() > 512 * 1024 {
                continue;
            }
            files += 1;
            if files > max_files {
                return out;
            }
            let Ok(text) = std::fs::read_to_string(&p) else { continue };
            let lines: Vec<&str> = text.lines().collect();
            for (i, l) in lines.iter().enumerate() {
                if let Some((sdk, _)) = CALLS.iter().find(|(_, n)| l.contains(n)) {
                    let window = lines[i..(i + 15).min(lines.len())].join("\n");
                    let tagged = TAGS.iter().any(|t| window.contains(t));
                    let rel = p.strip_prefix(dir).unwrap_or(&p).display().to_string();
                    out.push(Finding { file: rel, line: i + 1, sdk: sdk.to_string(), tagged, text: crate::init::redact(&l.trim().chars().take(120).collect::<String>()) });
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_finds_untagged_calls_and_skips_dependencies() {
        let dir = std::env::temp_dir().join(format!("pricelab-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/x")).unwrap();
        std::fs::write(dir.join("src/a.ts"), "const r = await openai.chat.completions.create({\n  model,\n  messages,\n});\n").unwrap();
        std::fs::write(
            dir.join("src/b.ts"),
            "await generateText({ model, prompt,\n providerOptions: { gateway: { user: id } } });\n",
        )
        .unwrap();
        std::fs::write(dir.join("node_modules/x/c.js"), "openai.chat.completions.create({})").unwrap();
        let f = scan(&dir, 1000);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(f.len(), 2);
        let a = f.iter().find(|x| x.file.ends_with("a.ts")).unwrap();
        assert!(!a.tagged);
        assert_eq!(a.line, 1);
        assert!(f.iter().find(|x| x.file.ends_with("b.ts")).unwrap().tagged);
    }
}
