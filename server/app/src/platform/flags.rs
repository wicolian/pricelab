//! feature flags: a short, typed list, off by default, read on every request.
//!
//! a flag is on for a workspace when the workspace says so, else when the
//! global value says so, else it is off. a new risky feature checks its flag
//! and does nothing new while the flag is off, so the live demo and self-hosted
//! servers see no change until someone turns it on. every change is a row in
//! the audit log, written in the same transaction as the change.
//!
//! the web app and the embed read flags at `GET /api/flags` (shape in
//! `server/contracts/flags.ts`, checked against this file by a test).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// every flag pricelab knows. add a variant here, in [`Flag::ALL`], and in `contracts/flags.ts`
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flag {
    /// the embeddable margin view for a customer's own app
    Embed,
    /// check pricelab's numbers against the Stripe ledger before showing them
    LedgerCheck,
    /// let a person approve an ontology draft from the ui
    OntologyApprove,
    /// what-if pricing: try a price on past customers before any switch
    WhatIf,
    /// the harness rule blocks or caps calls instead of only logging them
    HarnessEnforce,
    /// signed outgoing webhooks: `customer.went_negative`, `price_switch.done` and the rest
    WebhooksOut,
    /// the new read-only MCP tools beyond the six that exist (see mcp.rs)
    McpToolsV2,
    /// MCP write tools (draft, replay, propose and confirm a switch), with a scoped api key only
    McpWrite,
    /// a price switch through the api is a request first: propose, then an owner or admin confirms
    Approvals,
    /// the weekly margin digest and alerts, to test destinations only in this stack
    DigestDecision,
    /// HTTP 402 price quotes and paid requests for agents, test mode only
    AgentQuote,
    /// Publish the findings from the money lever checks on HTTP and MCP.
    MoneyLevers,
    /// the embed views a host app shows its own end customers: usage, next invoice, questions
    EmbedEndCustomer,
    /// rehearse a price switch for one customer before approval, sandbox only
    SwitchRehearsal,
}

impl Flag {
    pub const ALL: [Flag; 14] = [
        Flag::Embed,
        Flag::LedgerCheck,
        Flag::OntologyApprove,
        Flag::WhatIf,
        Flag::HarnessEnforce,
        Flag::WebhooksOut,
        Flag::McpToolsV2,
        Flag::McpWrite,
        Flag::Approvals,
        Flag::DigestDecision,
        Flag::AgentQuote,
        Flag::MoneyLevers,
        Flag::EmbedEndCustomer,
        Flag::SwitchRehearsal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Flag::Embed => "embed",
            Flag::LedgerCheck => "ledger_check",
            Flag::OntologyApprove => "ontology_approve",
            Flag::WhatIf => "what_if",
            Flag::HarnessEnforce => "harness_enforce",
            Flag::WebhooksOut => "webhooks_out",
            Flag::McpToolsV2 => "mcp_tools_v2",
            Flag::McpWrite => "mcp_write",
            Flag::Approvals => "approvals",
            Flag::DigestDecision => "digest_decision",
            Flag::AgentQuote => "agent_quote",
            Flag::MoneyLevers => "money_levers",
            Flag::EmbedEndCustomer => "embed_end_customer",
            Flag::SwitchRehearsal => "switch_rehearsal",
        }
    }

    pub fn parse(s: &str) -> Option<Flag> {
        Flag::ALL.into_iter().find(|f| f.as_str() == s)
    }

    /// what the flag is off by default. every flag today is a new risky feature: off
    #[allow(clippy::unused_self)] // a per-flag answer; every flag today says off
    pub fn default_on(self) -> bool {
        false
    }

    /// the flags whose stores are SQLite tables today (switch proposals and claims, webhook
    /// endpoints and deliveries, api key makers). a server on postgres keeps them off and refuses
    /// to turn them on, so their data is never held in one server's memory by mistake
    pub fn needs_sqlite(self) -> bool {
        matches!(self, Flag::WebhooksOut | Flag::Approvals | Flag::McpWrite | Flag::AgentQuote)
    }

    pub fn describe(self) -> &'static str {
        match self {
            Flag::Embed => "The margin view other apps can embed",
            Flag::LedgerCheck => "Check numbers against the Stripe ledger before they show",
            Flag::OntologyApprove => "Approve the pricing ontology from the app",
            Flag::WhatIf => "Try a price on past customers before a switch",
            Flag::HarnessEnforce => "The harness rule blocks or caps calls, not only logs them",
            Flag::WebhooksOut => "Signed webhooks for margin and switch events",
            Flag::McpToolsV2 => "The new read-only MCP tools",
            Flag::McpWrite => "MCP tools that draft, replay and switch, with a scoped api key",
            Flag::Approvals => "A price switch through the api is proposed, then confirmed by an owner or admin",
            Flag::DigestDecision => "The weekly margin digest in Slack and email (test destinations only)",
            Flag::AgentQuote => "HTTP 402 price quotes for agents, test mode only",
            Flag::MoneyLevers => "See money found and recovered across the five pricing checks",
            Flag::EmbedEndCustomer => "The billing view a host app shows each of its own customers",
            Flag::SwitchRehearsal => "Rehearse a price switch for one customer before approval, sandbox only",
        }
    }
}

/// where a value is set
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// every workspace on this server, unless the workspace says otherwise
    Global,
    Workspace(String),
}

/// the key the store uses for a scope
pub const GLOBAL_KEY: &str = "*";

impl Scope {
    pub fn key(&self) -> &str {
        match self {
            Scope::Global => GLOBAL_KEY,
            Scope::Workspace(id) => id,
        }
    }
}

/// a stored value: (scope key, flag name, on)
pub type Row = (String, String, bool);

/// where a flag's answer came from, so the ui can say "on for everyone" or "on here"
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Default,
    Global,
    Workspace,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct State {
    pub on: bool,
    pub source: Source,
}

/// every flag for one workspace (or for no workspace: global values only)
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FlagSet {
    pub workspace: Option<String>,
    pub flags: BTreeMap<Flag, bool>,
    pub detail: BTreeMap<Flag, State>,
}

impl FlagSet {
    pub fn on(&self, flag: Flag) -> bool {
        self.flags.get(&flag).copied().unwrap_or(flag.default_on())
    }
}

/// workspace value, else global value, else the default. rows for unknown flags are ignored
pub fn resolve(workspace: Option<&str>, rows: &[Row]) -> FlagSet {
    let mut flags = BTreeMap::new();
    let mut detail = BTreeMap::new();
    for flag in Flag::ALL {
        let find = |scope: &str| rows.iter().find(|(s, f, _)| s == scope && f == flag.as_str()).map(|r| r.2);
        let state = match (workspace.and_then(find), find(GLOBAL_KEY)) {
            (Some(on), _) => State { on, source: Source::Workspace },
            (None, Some(on)) => State { on, source: Source::Global },
            (None, None) => State { on: flag.default_on(), source: Source::Default },
        };
        flags.insert(flag, state.on);
        detail.insert(flag, state);
    }
    FlagSet { workspace: workspace.map(str::to_string), flags, detail }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(scope: &str, flag: &str, on: bool) -> Row {
        (scope.into(), flag.into(), on)
    }

    #[test]
    fn a_workspace_value_wins_over_the_global_one_and_nothing_set_means_off() {
        let rows = vec![row(GLOBAL_KEY, "embed", true), row("ws_b", "embed", false), row("ws_b", "what_if", true), row(GLOBAL_KEY, "gone_flag", true)];
        let a = resolve(Some("ws_a"), &rows);
        assert!(a.on(Flag::Embed));
        assert_eq!(a.detail[&Flag::Embed].source, Source::Global);
        assert!(!a.on(Flag::WhatIf));
        let b = resolve(Some("ws_b"), &rows);
        assert!(!b.on(Flag::Embed));
        assert!(b.on(Flag::WhatIf));
        let none = resolve(None, &[]);
        assert!(Flag::ALL.iter().all(|f| !none.on(*f) && none.detail[f].source == Source::Default));
    }

    /// the web app and the embed compile against contracts/flags.ts: it must name exactly these flags
    #[test]
    fn the_typescript_contract_lists_exactly_the_rust_flags() {
        let ts = include_str!("../../../contracts/flags.ts");
        let line = ts.lines().find(|l| l.starts_with("export type FlagName")).expect("FlagName type in contracts/flags.ts");
        let mut named: Vec<String> = line.split('"').skip(1).step_by(2).map(str::to_string).collect();
        named.sort();
        let mut rust: Vec<String> = Flag::ALL.iter().map(|f| f.as_str().to_string()).collect();
        rust.sort();
        assert_eq!(named, rust);
        let all = ts.lines().find(|l| l.starts_with("export const FLAG_NAMES")).expect("FLAG_NAMES in contracts/flags.ts");
        for f in Flag::ALL {
            assert!(all.contains(&format!("\"{}\"", f.as_str())), "FLAG_NAMES misses {}", f.as_str());
        }
    }

    /// the embed package ships its own copy of the contract: it must stay the same file
    #[test]
    fn the_embed_copy_of_the_flag_contract_matches_the_server_one() {
        let server = include_str!("../../../contracts/flags.ts");
        let embed = include_str!("../../../../embed/src/flags.ts");
        assert!(embed == server, "embed/src/flags.ts differs from server/contracts/flags.ts: copy the server file over");
    }
}
