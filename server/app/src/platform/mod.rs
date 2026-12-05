//! the governed platform: audit log, feature flags, roles, per-workspace keys,
//! rate limits and the storage they live in.
//!
//! [`Gov`] is the one handle the api uses. it stores in SQLite (accounts.db)
//! by default, so self-hosted servers and the live demo need nothing new.

pub mod audit;
pub mod flags;
pub mod limits;
pub mod members;
pub mod envelope;
pub mod metrics;
pub mod pg;
#[cfg(test)]
pub mod pg_tests;
pub mod roles;
pub mod sqlite;

use anyhow::Result;
use audit::{Actor, Entry, Event};
use flags::{Flag, FlagSet, Scope};
use members::Member;
use roles::Role;
use serde_json::json;

#[derive(Clone)]
enum Backend {
    Sqlite(sqlite::SqliteGov),
    Postgres(pg::PgGov),
}

/// the tenant id of server-level rows on postgres (sign-in accounts, invoice links): what accounts.db holds on SQLite
pub const SERVER_TENANT: &str = "_server";

/// a workspace's non-secret name. the workspace id is the browser session's credential (the
/// `pl_ws` cookie), so anything seen by someone other than that session (members, api keys,
/// audit targets, logs, Stripe metadata and webhook urls) names the workspace by this instead.
/// a one-way hash of the id: it opens nothing. the server's own workspace keeps its public name
pub fn handle(id: &str) -> String {
    use sha2::{Digest, Sha256};
    if id == crate::api::DEFAULT_WS {
        return id.to_string();
    }
    let d = Sha256::digest(format!("pricelab:workspace-handle:{id}").as_bytes());
    format!("wsh_{}", &hex::encode(d)[..24])
}

/// audit log and feature flags, behind one handle
#[derive(Clone)]
pub struct Gov {
    backend: Backend,
    /// per-workspace data keys under the master key (postgres only; none: no secrets are stored)
    pub envelope: Option<envelope::Envelope>,
    /// seconds between a delete request and the hard delete (`PRICELAB_DELETE_GRACE_SECS`, default 7 days)
    pub delete_grace_secs: i64,
    /// per api key rate limits
    pub limits: std::sync::Arc<limits::Limiter>,
}

pub const DELETE_GRACE_ENV: &str = "PRICELAB_DELETE_GRACE_SECS";

fn grace_from_env() -> i64 {
    std::env::var(DELETE_GRACE_ENV).ok().and_then(|v| v.trim().parse().ok()).filter(|n: &i64| *n >= 0).unwrap_or(7 * 86_400)
}

pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Gov {
    /// the default store: tables in the server-level SQLite file
    pub fn sqlite(db: crate::db::Db) -> Result<Self> {
        Ok(Self { backend: Backend::Sqlite(sqlite::SqliteGov::open(db)?), envelope: None, delete_grace_secs: grace_from_env(), limits: std::sync::Arc::default() })
    }

    /// the hosted store: postgres, as the app role, every query in a tenant transaction
    pub fn postgres(pg: pg::Pg) -> Self {
        Self { backend: Backend::Postgres(pg::PgGov { pg }), envelope: None, delete_grace_secs: grace_from_env(), limits: std::sync::Arc::default() }
    }

    /// "sqlite" or "postgres", for the health check
    pub fn kind(&self) -> &'static str {
        match &self.backend {
            Backend::Sqlite(_) => "sqlite",
            Backend::Postgres(_) => "postgres",
        }
    }

    /// the postgres pool, when this server runs on postgres
    pub fn pg(&self) -> Option<&pg::Pg> {
        match &self.backend {
            Backend::Postgres(p) => Some(&p.pg),
            Backend::Sqlite(_) => None,
        }
    }

    /// the same store with other rate limits (the server passes `LimitConfig::from_env()`)
    /// seal workspace secrets with per-workspace data keys under this master key
    pub fn with_envelope(mut self, env: Option<envelope::Envelope>) -> Self {
        self.envelope = env;
        self
    }

    pub fn with_limits(mut self, cfg: limits::LimitConfig) -> Self {
        self.limits = std::sync::Arc::new(limits::Limiter::new(cfg));
        self
    }

    /// every flag for a workspace (None: global values only), read now, never cached
    pub async fn flags(&self, workspace: Option<&str>) -> Result<FlagSet> {
        let rows = match &self.backend {
            Backend::Sqlite(s) => s.flag_rows(workspace)?,
            Backend::Postgres(p) => p.flag_rows(workspace).await?,
        };
        let mut set = flags::resolve(workspace, &rows);
        if let Backend::Postgres(_) = &self.backend {
            // their stores are SQLite only: off on postgres, whatever a row says
            for flag in Flag::ALL.into_iter().filter(|f| f.needs_sqlite()) {
                set.flags.insert(flag, false);
                set.detail.insert(flag, flags::State { on: false, source: flags::Source::Default });
            }
        }
        Ok(set)
    }

    /// is this flag on for this workspace. a store error reads as off (fail closed) and is logged
    pub async fn flag_on(&self, flag: Flag, workspace: &str) -> bool {
        match self.flags(Some(workspace)).await {
            Ok(set) => set.on(flag),
            Err(e) => {
                tracing::error!(target: "pricelab::flags", flag = flag.as_str(), workspace, "flag read failed, treating as off: {e:#}");
                false
            }
        }
    }

    /// turn a flag on or off and write who did it to the audit log, in one transaction
    pub async fn set_flag(&self, flag: Flag, scope: Scope, on: bool, actor: Actor) -> Result<FlagSet> {
        let workspace = match &scope {
            Scope::Global => None,
            Scope::Workspace(id) => Some(id.clone()),
        };
        let before = self.flags(workspace.as_deref()).await?.on(flag);
        let ev = Event {
            tenant: workspace.clone().unwrap_or_else(|| audit::PLATFORM_TENANT.into()),
            actor,
            action: "flag.changed".into(),
            target_type: "flag".into(),
            target_id: flag.as_str().into(),
            detail: json!({"scope": scope.key(), "on": on, "was_on": before}),
        };
        match &self.backend {
            Backend::Sqlite(s) => {
                s.set_flag(scope.key(), flag.as_str(), on, ev, now())?;
            }
            Backend::Postgres(p) => {
                p.set_flag(scope.key(), flag.as_str(), on, ev, now()).await?;
            }
        }
        tracing::info!(target: "pricelab::flags", flag = flag.as_str(), scope = scope.key(), on, "flag changed");
        self.flags(workspace.as_deref()).await
    }

    /// add one row to a tenant's audit log
    pub async fn record(&self, ev: Event) -> Result<Entry> {
        match &self.backend {
            Backend::Sqlite(s) => s.append(ev, now()),
            Backend::Postgres(p) => p.append(ev, now()).await,
        }
    }

    /// a tenant's audit rows, oldest first
    pub async fn audit(&self, tenant: &str) -> Result<Vec<Entry>> {
        match &self.backend {
            Backend::Sqlite(s) => s.audit(tenant),
            Backend::Postgres(p) => p.audit(tenant).await,
        }
    }

    /// the role of a workspace's browser session: owner, recorded at first use
    pub async fn session_role(&self, workspace: &str) -> Result<Role> {
        match &self.backend {
            Backend::Sqlite(s) => s.session_role(workspace, now()),
            Backend::Postgres(p) => p.session_role(workspace, now()).await,
        }
    }

    /// invite a member with a role. the token is returned once and never stored
    pub async fn add_member(&self, workspace: &str, role: Role, name: &str, by: Actor) -> Result<(String, Member)> {
        let token = members::new_token()?;
        let m = Member {
            id: format!("mem_{}", uuid::Uuid::new_v4().simple()),
            workspace: workspace.into(),
            kind: "member".into(),
            role,
            name: name.into(),
            prefix: Some(members::shown_prefix(&token)),
            created_at: now(),
            created_by: format!("{}:{}", by.kind, by.id),
            revoked_at: None,
        };
        let ev = Event {
            tenant: workspace.into(),
            actor: by,
            action: "member.invited".into(),
            target_type: "member".into(),
            target_id: m.id.clone(),
            detail: json!({"role": role, "prefix": m.prefix}),
        };
        match &self.backend {
            Backend::Sqlite(s) => s.add_member(&m, &members::token_hash(&token), ev, now())?,
            Backend::Postgres(p) => p.add_member(&m, &members::token_hash(&token), ev, now()).await?,
        };
        Ok((token, m))
    }

    /// the member a token belongs to, if it is known and not revoked
    pub async fn find_member(&self, token: &str) -> Result<Option<Member>> {
        let found = match &self.backend {
            Backend::Sqlite(s) => s.find_member(&members::token_hash(token))?,
            Backend::Postgres(p) => p.find_member(&members::token_hash(token)).await?,
        };
        Ok(found.filter(|m| m.revoked_at.is_none()))
    }

    pub async fn members(&self, workspace: &str) -> Result<Vec<Member>> {
        match &self.backend {
            Backend::Sqlite(s) => s.members(workspace),
            Backend::Postgres(p) => p.members(workspace).await,
        }
    }

    pub async fn revoke_member(&self, workspace: &str, id: &str, by: Actor) -> Result<bool> {
        let ev = Event {
            tenant: workspace.into(),
            actor: by,
            action: "member.revoked".into(),
            target_type: "member".into(),
            target_id: id.into(),
            detail: json!({}),
        };
        match &self.backend {
            Backend::Sqlite(s) => s.revoke_member(workspace, id, ev, now()),
            Backend::Postgres(p) => p.revoke_member(workspace, id, ev, now()).await,
        }
    }

    fn env(&self) -> Result<&envelope::Envelope> {
        self.envelope.as_ref().ok_or_else(|| anyhow::anyhow!("no master key: set {}", envelope::MASTER_KEY_ENV))
    }

    /// seal a workspace secret under its data key (postgres with a master key only)
    pub async fn put_secret(&self, tenant: &str, kind: &str, plain: &str) -> Result<()> {
        match &self.backend {
            Backend::Postgres(p) => p.put_secret(self.env()?, tenant, kind, plain, now()).await,
            Backend::Sqlite(_) => anyhow::bail!("workspace secrets are stored on postgres only"),
        }
    }

    pub async fn get_secret(&self, tenant: &str, kind: &str) -> Result<Option<String>> {
        match &self.backend {
            Backend::Postgres(p) => p.get_secret(self.env()?, tenant, kind).await,
            Backend::Sqlite(_) => Ok(None),
        }
    }

    pub async fn forget_secret(&self, tenant: &str, kind: &str) -> Result<()> {
        match &self.backend {
            Backend::Postgres(p) => p.forget_secret(tenant, kind).await,
            Backend::Sqlite(_) => Ok(()),
        }
    }

    /// ask for a workspace to be deleted after the grace period
    pub async fn request_delete(&self, tenant: &str, grace_secs: i64, by: Actor) -> Result<Deletion> {
        let at = now();
        let ev = Event { tenant: tenant.into(), actor: by, action: "workspace.delete_requested".into(), target_type: "workspace".into(), target_id: handle(tenant), detail: json!({"purge_after": at + grace_secs}) };
        match &self.backend {
            Backend::Sqlite(s) => s.request_delete(tenant, at, at + grace_secs, ev)?,
            Backend::Postgres(p) => p.request_delete(tenant, at, at + grace_secs, ev).await?,
        };
        self.deletion(tenant).await?.ok_or_else(|| anyhow::anyhow!("the delete request was not stored"))
    }

    pub async fn cancel_delete(&self, tenant: &str, by: Actor) -> Result<bool> {
        let ev = Event { tenant: tenant.into(), actor: by, action: "workspace.delete_cancelled".into(), target_type: "workspace".into(), target_id: handle(tenant), detail: json!({}) };
        match &self.backend {
            Backend::Sqlite(s) => s.cancel_delete(tenant, now(), ev),
            Backend::Postgres(p) => p.cancel_delete(tenant, now(), ev).await,
        }
    }

    pub async fn deletion(&self, tenant: &str) -> Result<Option<Deletion>> {
        match &self.backend {
            Backend::Sqlite(s) => s.deletion(tenant),
            Backend::Postgres(p) => p.deletion(tenant).await,
        }
    }

    /// workspaces whose grace period is over, not cancelled, not yet purged
    pub async fn due_deletions(&self, at: i64) -> Result<Vec<String>> {
        match &self.backend {
            Backend::Sqlite(s) => s.due_deletions(at),
            Backend::Postgres(p) => p.due_deletions(at).await,
        }
    }

    /// hard delete of the governed rows (and on postgres all tenant rows and the data key).
    /// the caller removes the workspace's own data store first
    pub async fn purge(&self, tenant: &str, by: Actor) -> Result<Entry> {
        let ev = Event { tenant: tenant.into(), actor: by, action: "workspace.purged".into(), target_type: "workspace".into(), target_id: handle(tenant), detail: json!({}) };
        match &self.backend {
            Backend::Sqlite(s) => s.purge(tenant, now(), ev),
            Backend::Postgres(p) => p.purge(tenant, now(), ev).await,
        }
    }
}

/// a workspace delete request
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Deletion {
    pub requested_at: i64,
    pub purge_after: i64,
    pub cancelled_at: Option<i64>,
    pub purged_at: Option<i64>,
}
