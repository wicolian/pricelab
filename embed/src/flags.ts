// pricelab feature flags, as the server sends them at GET /api/flags.
// the server's list is server/app/src/platform/flags.rs; a rust test fails when the two differ.
// copy this file into the web app or the embed; do not edit the names here alone.

export type FlagName = "embed" | "ledger_check" | "ontology_approve" | "what_if" | "harness_enforce" | "webhooks_out" | "mcp_tools_v2" | "mcp_write" | "approvals" | "digest_decision" | "agent_quote" | "money_levers" | "embed_end_customer" | "switch_rehearsal";

export const FLAG_NAMES: readonly FlagName[] = ["embed", "ledger_check", "ontology_approve", "what_if", "harness_enforce", "webhooks_out", "mcp_tools_v2", "mcp_write", "approvals", "digest_decision", "agent_quote", "money_levers", "embed_end_customer", "switch_rehearsal"] as const;

/** where the answer came from: nothing set (off), the server-wide value, or this workspace's value */
export type FlagSource = "default" | "global" | "workspace";

export interface FlagState {
  on: boolean;
  source: FlagSource;
}

export interface FlagInfo {
  flag: FlagName;
  description: string;
}

/** GET /api/flags: read only, for the request's workspace (cookie, or the server's own) */
export interface FlagsResponse {
  /** null when the server has no workspace for this request: global values only */
  workspace: string | null;
  flags: Record<FlagName, boolean>;
  detail: Record<FlagName, FlagState>;
  known: FlagInfo[];
}

/** PUT /api/flags/{flag}: owner or admin for "workspace", the server owner token for "global" */
export interface FlagChange {
  on: boolean;
  scope?: "workspace" | "global";
}

/** a flag the server does not send reads as off */
export function flagOn(res: FlagsResponse | null | undefined, flag: FlagName): boolean {
  return res?.flags?.[flag] === true;
}
