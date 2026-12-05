//! MCP tools past the first six read-only ones, each behind a flag and, for writes, a scoped api key.
//!
//! - `mcp_tools_v2` adds read tools: `customer_margin` and `switch_status`.
//! - `mcp_write` adds write tools, only for an api key sent as `Authorization: Bearer pl_test_...`
//!   (never for a read-only MCP token, never in the path), and only those the key's scopes allow:
//!   `draft_prices` needs `write`, `run_replay` needs `switch:write`, `propose_switch` needs
//!   `switch:write` (and the `approvals` flag), `confirm_switch` needs `switch:approve`.
//!
//! a switch from MCP is two calls, like over http: `propose_switch` returns the diff and a
//! confirmation id that works once for 15 minutes; `confirm_switch` with that id runs it, and
//! a person (or key) other than the proposer must confirm when the workspace has two or more
//! owners and admins. every tool runs the same function as its /v1 route.

use super::super::{App, Ws, make_proposals_for, start_replay_for};
use super::{Principal, act, engine, findings, lever_routes, quotes};
use crate::keys::Scope;
use crate::platform::flags::Flag;
use serde_json::{Value, json};
use std::sync::Arc;

struct Extra {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    input: fn() -> Value,
    /// None: a read tool behind mcp_tools_v2. Some: a write tool behind mcp_write, needing this scope
    scope: Option<Scope>,
    destructive: bool,
}

fn no_input() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

fn customer_input() -> Value {
    json!({"type": "object", "properties": {"customer": {"type": "string", "description": "The Stripe customer id, cus_..."}}, "required": ["customer"], "additionalProperties": false})
}

fn switch_input() -> Value {
    json!({"type": "object", "properties": {"switch": {"type": "string", "description": "sw_... to read one; leave out for the newest five"}}, "additionalProperties": false})
}

fn propose_input() -> Value {
    json!({"type": "object", "properties": {
        "model": {"type": "string", "description": "The draft's id, from pricing_models"},
        "customers": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 500, "description": "Stripe customer ids to move"}
    }, "required": ["model", "customers"], "additionalProperties": false})
}

fn confirm_input() -> Value {
    json!({"type": "object", "properties": {
        "switch": {"type": "string", "description": "sw_..., from propose_switch"},
        "confirmation_id": {"type": "string", "description": "swc_..., from propose_switch. It works once"}
    }, "required": ["switch", "confirmation_id"], "additionalProperties": false})
}

const EXTRA: [Extra; 6] = [
    Extra {
        name: "customer_margin",
        title: "One customer's margin",
        description: "One customer's billed amount, AI cost, margin, loss a month, costliest feature, and whether the cost is from records or an estimate. Read only.",
        input: customer_input,
        scope: None,
        destructive: false,
    },
    Extra {
        name: "switch_status",
        title: "Switch status",
        description: "A proposed or confirmed price switch: its diff, who proposed and confirmed it, and its Stripe step receipts. Read only.",
        input: switch_input,
        scope: None,
        destructive: false,
    },
    Extra {
        name: "draft_prices",
        title: "Draft pricing models",
        description: "Draft new pricing models from the workspace's margin (about 20 seconds). Replaces the old drafts. Changes nothing in Stripe.",
        input: no_input,
        scope: Some(Scope::Write),
        destructive: false,
    },
    Extra {
        name: "run_replay",
        title: "Replay the last 90 days",
        description: "Price the last 90 days under each draft with Stripe invoice previews, in the background. Read the answer with replay_results. Changes nothing a customer pays.",
        input: no_input,
        scope: Some(Scope::SwitchWrite),
        destructive: false,
    },
    Extra {
        name: "propose_switch",
        title: "Propose a price switch",
        description: "Propose moving customers to a draft. Returns the exact diff and a confirmation id that works once for 15 minutes. Changes nothing in Stripe until an owner or admin confirms.",
        input: propose_input,
        scope: Some(Scope::SwitchWrite),
        destructive: false,
    },
    Extra {
        name: "confirm_switch",
        title: "Confirm a price switch",
        description: "Run a proposed switch on Stripe with its confirmation id. Moves money: customers' next bills change. Only the exact proposed diff runs, and only if the replay and drafts did not change.",
        input: confirm_input,
        scope: Some(Scope::SwitchApprove),
        destructive: true,
    },
];

/// which extra tools this caller sees in this workspace
async fn visible(app: &App, ws: &Ws, key: Option<&crate::keys::KeyRecord>) -> Vec<&'static Extra> {
    let v2 = app.gov.flag_on(Flag::McpToolsV2, &ws.id).await;
    let write = key.is_some() && app.gov.flag_on(Flag::McpWrite, &ws.id).await;
    let approvals = app.gov.flag_on(Flag::Approvals, &ws.id).await;
    let maker = match key {
        Some(key) if write => super::key_maker(app, ws, &key.id).await.ok(),
        _ => None,
    };
    EXTRA
        .iter()
        .filter(|t| match t.scope {
            None => v2,
            Some(s) => {
                // propose and confirm need the approvals flag; a replay only needs the scope
                let switch = matches!(s, Scope::SwitchWrite | Scope::SwitchApprove) && t.name != "run_replay";
                write && key.is_some_and(|k| k.scopes.contains(&s)) && maker.as_ref().is_some_and(|m| m.permits(s)) && (!switch || approvals)
            }
        })
        .collect()
}

/// the extra tools for tools/list, in the same shape as the first six
pub async fn list(app: &App, ws: &Ws, key: Option<&crate::keys::KeyRecord>) -> Vec<Value> {
    let mut tools: Vec<Value> = visible(app, ws, key)
        .await
        .into_iter()
        .map(|t| {
            let read_only = t.scope.is_none();
            json!({
                "name": t.name, "title": t.title, "description": t.description, "inputSchema": (t.input)(),
                "annotations": {"title": t.title, "readOnlyHint": read_only, "destructiveHint": t.destructive, "idempotentHint": read_only, "openWorldHint": false},
            })
        })
        .collect();
    tools.extend(engine_tools(app, ws, key).await.into_iter().map(|tool| {
        json!({
            "name": tool.name, "title": tool.title, "description": tool.description, "inputSchema": (tool.input)(),
            "annotations": {"title": tool.title, "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        })
    }));
    tools
}

struct EngineTool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    flag: Flag,
    input: fn() -> Value,
}

fn period() -> Value {
    json!({"type":"object","required":["to","usage"],"additionalProperties":false,
        "properties":{
            "to":{"type":"string","format":"date"},
            "usage":{"type":"array","items":{"type":"object","required":["day","meter","quantity"],
                "properties":{"day":{"type":"string","format":"date"},"time":{"type":"string"},"meter":{"type":"string"},
                    "tenant":{"type":"string"},"quantity":{"type":"integer"}}}}
        }
    })
}

fn contract_ref() -> Value {
    json!({"oneOf":[{"type":"string","description":"Approved contract ID in this workspace"},
        {"type":"object","description":"Inline pricing engine contract, including its price book and billing terms"}]})
}

fn contract_input() -> Value {
    json!({"type":"object","required":["contract","period"],"additionalProperties":false,
        "properties":{"contract":contract_ref(),"period":period()}})
}

fn whatif_input() -> Value {
    json!({"type":"object","required":["current","proposed","period","cost_cents"],"additionalProperties":false,
        "properties":{"current":contract_ref(),"proposed":contract_ref(),"period":period(),
            "cost_cents":{"type":"integer","minimum":0}}})
}

fn replay_input() -> Value {
    json!({"type":"object","required":["rows"],"additionalProperties":false,
        "properties":{"rows":{"type":"array","items":contract_input(),"minItems":1,"maxItems":100}}})
}

fn quote_input() -> Value {
    json!({"type":"object","required":["feature","expected_cost_micros"],"additionalProperties":false,
        "properties":{"feature":{"type":"string"},"expected_cost_micros":{"type":"integer","minimum":1},
            "customer":{"type":"string","description":"Customer ID, omitted for an anonymous payer"}}})
}

fn findings_page() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "limit":{"type":"integer","minimum":1,"maximum":100},
        "cursor":{"type":"string","description":"next_cursor from the previous page"}
    }})
}

const ENGINE_TOOLS: [EngineTool; 9] = [
    EngineTool { name: "pricing_contracts", title: "Approved pricing contracts", description: "List approved pricing contracts in this workspace.", flag: Flag::WhatIf, input: no_input },
    EngineTool { name: "price_contract", title: "Price a contract", description: "Validate a pricing contract and compute invoice lines through a cutoff from supplied usage.", flag: Flag::WhatIf, input: contract_input },
    EngineTool { name: "pricing_whatif", title: "Compare two contracts", description: "Compute what current and proposed contracts would bill for the same recorded usage and cost.", flag: Flag::WhatIf, input: whatif_input },
    EngineTool { name: "replay_contracts", title: "Replay contracts", description: "Price recorded contract periods in the pricelab engine.", flag: Flag::WhatIf, input: replay_input },
    EngineTool { name: "money_levers", title: "Money found and recovered", description: "Read findings, safe next actions and the found and recovered totals.", flag: Flag::MoneyLevers, input: no_input },
    EngineTool { name: "quote_request", title: "Preview an agent price quote", description: "Calculate the sandbox quote price per ontology unit. Use POST /v1/quotes to issue a quote ID.", flag: Flag::AgentQuote, input: quote_input },
    EngineTool { name: "agent_request_margin", title: "Simulated agent request margin", description: "Read the last 90 days of simulated agent receipts and expected gross margin.", flag: Flag::AgentQuote, input: no_input },
    EngineTool { name: "list_findings", title: "Ranked findings", description: "Read one page of this workspace's findings, ordered by signed monthly USD cents.", flag: Flag::FindingsHome, input: findings_page },
    EngineTool { name: "money_found", title: "Open money found", description: "Read the signed monthly USD total of open findings in this workspace.", flag: Flag::FindingsHome, input: no_input },
];

async fn engine_tools(app: &App, ws: &Ws, key: Option<&crate::keys::KeyRecord>) -> Vec<&'static EngineTool> {
    let Ok(flags) = app.gov.flags(Some(&ws.id)).await else { return vec![] };
    let v2 = flags.on(Flag::McpToolsV2);
    let maker = match key {
        Some(k) if v2 && (flags.on(Flag::MoneyLevers) || flags.on(Flag::AgentQuote)) => super::key_maker(app, ws, &k.id).await.ok(),
        _ => None,
    };
    let money = matches!(maker, Some(super::KeyMaker::Active(role)) if crate::platform::roles::MONEY.has(role));
    let agent = money && key.is_some_and(|k| k.scopes.contains(&Scope::QuoteWrite))
        && !super::super::is_demo(app, ws) && quotes::need_test(ws).is_ok() && quotes::need_sqlite(app).is_ok();
    let findings_read = flags.on(Flag::FindingsHome) && match key {
        Some(k) => k.scopes.contains(&Scope::Read) && super::key_maker(app, ws, &k.id).await.is_ok_and(|m| m.permits(Scope::Read)),
        None => true,
    };
    ENGINE_TOOLS.iter().filter(|t| flags.on(t.flag) && match t.flag {
        Flag::FindingsHome => findings_read,
        _ if !v2 => false,
        Flag::MoneyLevers => money,
        Flag::AgentQuote => agent,
        Flag::WhatIf => key.is_none_or(|k| k.scopes.contains(&Scope::OntologyRead)),
        _ => false,
    }).collect()
}

fn args_as<T: serde::de::DeserializeOwned>(args: &Value) -> Result<T, super::V1Error> {
    serde_json::from_value(args.clone()).map_err(|e| super::V1Error::bad(e.to_string()))
}

fn tool_json<T: serde::Serialize>(result: Result<T, super::V1Error>) -> Result<Value, String> {
    result.and_then(|out| serde_json::to_value(out).map_err(super::V1Error::internal)).map_err(text)
}

fn text(e: super::error::V1Error) -> String {
    format!("{} ({})", e.message, e.code.as_str())
}

/// answer an extra tool. None: not a tool this caller sees here (the caller says "unknown tool").
/// Some(Err): the tool ran and refused, in words for the person
pub async fn call(app: &App, ws: &Arc<Ws>, key: Option<&crate::keys::KeyRecord>, demo: bool, name: &str, args: &Value) -> Option<Result<Value, String>> {
    if ENGINE_TOOLS.iter().any(|t| t.name == name) {
        let tool = engine_tools(app, ws, key).await.into_iter().find(|t| t.name == name)?;
        tracing::info!(target: "pricelab::mcp", workspace = %ws.id, tool = tool.name, "pricing read called");
        return Some(match tool.name {
            "list_findings" => match if args.is_null() { Ok(super::page::PageQuery::default()) } else { args_as(args) } {
                Ok(query) => tool_json(findings::list_core(app, ws, demo, false, false, &query).await),
                Err(err) => Err(text(err)),
            },
            "money_found" => tool_json(findings::money_core(app, ws).await),
            "pricing_contracts" => tool_json(engine::list(ws)),
            "price_contract" => tool_json(args_as(args).and_then(|input| engine::contract(ws, input))),
            "pricing_whatif" => tool_json(args_as(args).and_then(|input| engine::compare(ws, input))),
            "replay_contracts" => tool_json(args_as(args).and_then(|input| engine::replay(ws, input))),
            "money_levers" => lever_routes::read(app, ws).await.map_err(text),
            "quote_request" => tool_json(args_as(args).and_then(|input| quotes::preview(ws, input))),
            "agent_request_margin" => tool_json(quotes::revenue(ws)),
            _ => return None,
        });
    }
    let tool = visible(app, ws, key).await.into_iter().find(|t| t.name == name)?;
    let who = key.map(|k| Principal::key(app, k))?;
    let str_arg = |k: &str| args[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    tracing::info!(target: "pricelab::mcp", workspace = %ws.id, tool = tool.name, key = %who.actor.id, "mcp tool called");
    let out = match tool.name {
        "customer_margin" => {
            let Some(id) = str_arg("customer") else { return Some(Err("Name a customer: {\"customer\": \"cus_...\"}".into())) };
            let a = match super::see::analysis(ws) {
                Ok(a) => a,
                Err(e) => return Some(Err(text(e))),
            };
            let m = super::meta(ws, demo);
            match a.customers.iter().find(|c| c.id == id) {
                Some(c) => Ok(json!({"customer": super::see::row_json(ws, &a, c, m.sync_complete), "meta": m})),
                None => Err("No customer with that id in this workspace".into()),
            }
        }
        "switch_status" => super::act::status_json(ws, str_arg("switch").as_deref()).map_err(text),
        "draft_prices" => match make_proposals_for(app, ws).await {
            Ok(p) => {
                super::audit(app, ws, &who, "drafts.made", "drafts", &p.hash, json!({"via": "mcp"})).await;
                Ok(json!({"drafts": p.models.iter().map(|m| json!({"id": m.id, "name": m.name, "headline": m.headline})).collect::<Vec<_>>(), "recommended": p.recommended, "next": "run_replay, then replay_results"}))
            }
            Err(e) => Err(e.1),
        },
        "run_replay" => {
            if let Err(e) = super::decide::need_engine_replay(app, ws).await {
                return Some(Err(text(e)));
            }
            match start_replay_for(app, ws) {
            Ok(r) => {
                super::audit(app, ws, &who, "replay.started", "replay", &super::decide::replay_id(&r), json!({"via": "mcp"})).await;
                Ok(json!({"replay": super::decide::replay_id(&r), "status": r.status, "next": "replay_results, in a minute or two"}))
            }
            Err(e) => Err(e.1),
            }
        },
        "propose_switch" => {
            let customers: Vec<String> = args["customers"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let Some(model) = str_arg("model") else { return Some(Err("Name the draft: {\"model\": \"...\"}".into())) };
            act::propose_core(app, ws, &who, demo, act::ProposeIn { model, customers }).await.map(|o| serde_json::to_value(o).unwrap_or_default()).map_err(text)
        }
        "confirm_switch" => {
            let (Some(id), Some(c)) = (str_arg("switch"), str_arg("confirmation_id")) else {
                return Some(Err("Send the switch id and its confirmation id".into()));
            };
            act::confirm_core(app, ws, &who, demo, &id, &c).await.map(|o| serde_json::to_value(o).unwrap_or_default()).map_err(text)
        }
        _ => return None,
    };
    Some(out)
}

/// what a key's MCP session may do, for the server's instructions
pub fn key_note(key: Option<&crate::keys::KeyRecord>) -> &'static str {
    match key {
        Some(_) => " You are connected with an api key: write tools appear only for its scopes and the workspace's flags. A price switch is two calls: propose_switch, then confirm_switch by an owner or admin.",
        None => "",
    }
}
