//! the governed platform: audit log, feature flags, roles, per-workspace keys,
//! rate limits and the storage they live in.
//!
//! [`Gov`] is the one handle the api uses. it stores in SQLite (accounts.db)
//! by default, so self-hosted servers and the live demo need nothing new.

pub mod audit;
pub mod flags;
pub mod sqlite;

use anyhow::Result;
use audit::{Actor, Entry, Event};
use flags::{Flag, FlagSet, Scope};
use serde_json::json;

#[derive(Clone)]
enum Backend {
    Sqlite(sqlite::SqliteGov),
}

/// audit log and feature flags, behind one handle
#[derive(Clone)]
pub struct Gov {
    backend: Backend,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Gov {
    /// the default store: tables in the server-level SQLite file
    pub fn sqlite(db: crate::db::Db) -> Result<Self> {
        Ok(Self { backend: Backend::Sqlite(sqlite::SqliteGov::open(db)?) })
    }

    /// every flag for a workspace (None: global values only), read now, never cached
    pub async fn flags(&self, workspace: Option<&str>) -> Result<FlagSet> {
        let rows = match &self.backend {
            Backend::Sqlite(s) => s.flag_rows(workspace)?,
        };
        Ok(flags::resolve(workspace, &rows))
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
        }
        tracing::info!(target: "pricelab::flags", flag = flag.as_str(), scope = scope.key(), on, "flag changed");
        self.flags(workspace.as_deref()).await
    }

    /// add one row to a tenant's audit log
    pub async fn record(&self, ev: Event) -> Result<Entry> {
        match &self.backend {
            Backend::Sqlite(s) => s.append(ev, now()),
        }
    }

    /// a tenant's audit rows, oldest first
    pub async fn audit(&self, tenant: &str) -> Result<Vec<Entry>> {
        match &self.backend {
            Backend::Sqlite(s) => s.audit(tenant),
        }
    }
}
