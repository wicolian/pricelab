//! postgres boundary tests. they run when `PRICELAB_TEST_PG_URL` is set (ci's postgres job,
//! or a Neon branch made for the run) and skip with a message otherwise, so
//! `cargo test` with no database still passes. the url's role must own the schema:
//! the tests run the migrations with it, then act as `pricelab_app`.

use super::audit::{Actor, Event};
use super::pg::{Pg, TenantId};
use super::{Gov, flags::Flag, flags::Scope, roles::Role};
use sqlx::Row;

pub fn url() -> Option<String> {
    let u = std::env::var("PRICELAB_TEST_PG_URL").ok().filter(|u| !u.trim().is_empty());
    if u.is_none() {
        eprintln!("postgres test skipped: PRICELAB_TEST_PG_URL is not set (ci runs these in its postgres job)");
    }
    u
}

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

/// migrations (once per test process) and a pool acting as the app role
pub async fn app_pool() -> Option<Pg> {
    let url = url()?;
    MIGRATED.get_or_init(|| async { Pg::migrate(&url).await.expect("migrations run") }).await;
    Some(Pg::connect(&url, 4).await.expect("connect as the app role"))
}

/// the owner, for the checks the app role cannot make
async fn owner_pool() -> Option<sqlx::PgPool> {
    let url = url()?;
    Some(sqlx::PgPool::connect(&url).await.expect("connect as owner"))
}

pub fn tenant() -> String {
    format!("t_{}", uuid::Uuid::new_v4().simple())
}

const TENANT_TABLES: [&str; 9] = ["audit_log", "feature_flags", "members", "tenant_keys", "tenant_secrets", "kv", "cost_events", "audr_records", "api_keys"];
/// routing tables: a hash or a time to a tenant id, no tenant data
const ROUTING_TABLES: [&str; 3] = ["member_tokens", "deletion_queue", "api_key_routes"];

async fn put_kv(pg: &Pg, tenant: &str, key: &str) {
    let mut tx = pg.tenant(&TenantId::new(tenant).unwrap()).await.unwrap();
    sqlx::query("insert into pricelab.kv(tenant_id, key, value, updated) values ($1, $2, '\"v\"', 1)")
        .bind(tenant)
        .bind(key)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// T1: every table in the app schema is a tenant table with forced row level security and a
/// policy, or one of the listed routing tables. a new table without a policy fails here
#[tokio::test(flavor = "multi_thread")]
async fn t1_every_table_has_forced_row_level_security_and_a_policy() {
    let Some(_) = app_pool().await else { return };
    let owner = owner_pool().await.unwrap();
    let rows = sqlx::query(
        "select c.relname, c.relrowsecurity, c.relforcerowsecurity,
                (select count(*) from pg_policy p where p.polrelid = c.oid) as policies
         from pg_class c join pg_namespace n on n.oid = c.relnamespace
         where n.nspname = 'pricelab' and c.relkind in ('r', 'p') order by 1",
    )
    .fetch_all(&owner)
    .await
    .unwrap();
    let mut tenant_tables = vec![];
    for r in &rows {
        let name: String = r.get(0);
        if ROUTING_TABLES.contains(&name.as_str()) {
            continue;
        }
        let (rls, forced, policies): (bool, bool, i64) = (r.get(1), r.get(2), r.get(3));
        assert!(rls && forced && policies > 0, "{name}: rls {rls}, forced {forced}, policies {policies}");
        tenant_tables.push(name);
    }
    let mut want: Vec<String> = TENANT_TABLES.iter().map(ToString::to_string).collect();
    want.sort();
    assert_eq!(tenant_tables, want);
    // the app role cannot bypass it
    let bypass: bool = sqlx::query_scalar("select rolbypassrls from pg_roles where rolname = 'pricelab_app'").fetch_one(&owner).await.unwrap();
    assert!(!bypass);
}

/// T2: the app role with no tenant set reads 0 rows from every tenant table, even with rows in them
#[tokio::test(flavor = "multi_thread")]
async fn t2_no_tenant_set_reads_zero_rows() {
    let Some(pg) = app_pool().await else { return };
    let a = tenant();
    put_kv(&pg, &a, "k").await;
    let gov = Gov::postgres(pg.clone());
    gov.record(Event { tenant: a.clone(), actor: Actor::operator(), action: "test.done".into(), target_type: "t".into(), target_id: "1".into(), detail: serde_json::json!({}) })
        .await
        .unwrap();
    let mut conn = pg.pool().acquire().await.unwrap();
    let who: String = sqlx::query_scalar("select current_user::text").fetch_one(&mut *conn).await.unwrap();
    assert_eq!(who, "pricelab_app");
    for t in TENANT_TABLES {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from pricelab.{t} where tenant_id <> '*'"))).fetch_one(&mut *conn).await.unwrap();
        assert_eq!(n, 0, "{t} leaked {n} rows with no tenant set");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_cannot_read_or_write_another_tenants_rows() {
    let Some(pg) = app_pool().await else { return };
    let (a, b) = (tenant(), tenant());
    put_kv(&pg, &a, "secret").await;
    let mut tx = pg.tenant(&TenantId::new(&b).unwrap()).await.unwrap();
    let seen: i64 = sqlx::query_scalar("select count(*) from pricelab.kv where tenant_id = $1").bind(&a).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(seen, 0, "b reads a's row");
    let changed = sqlx::query("update pricelab.kv set value = '\"x\"' where tenant_id = $1").bind(&a).execute(&mut *tx).await.unwrap().rows_affected();
    assert_eq!(changed, 0, "b changes a's row");
    let gone = sqlx::query("delete from pricelab.kv where tenant_id = $1").bind(&a).execute(&mut *tx).await.unwrap().rows_affected();
    assert_eq!(gone, 0, "b deletes a's row");
    tx.commit().await.unwrap();
    // writing a row in a's name from b's transaction is refused by the policy
    let mut tx = pg.tenant(&TenantId::new(&b).unwrap()).await.unwrap();
    let err = sqlx::query("insert into pricelab.kv(tenant_id, key, value, updated) values ($1, 'planted', '1', 1)").bind(&a).execute(&mut *tx).await.unwrap_err();
    assert!(err.to_string().contains("row-level security"), "{err}");
    drop(tx);
    // a still has exactly its own row, unchanged
    let mut tx = pg.tenant(&TenantId::new(&a).unwrap()).await.unwrap();
    let v: Vec<(String, String)> = sqlx::query_as("select key, value from pricelab.kv").fetch_all(&mut *tx).await.unwrap();
    assert_eq!(v, vec![("secret".to_string(), "\"v\"".to_string())]);
}

/// T12: the app role cannot change or remove an audit row; the owner is stopped by the trigger
#[tokio::test(flavor = "multi_thread")]
async fn t12_an_audit_row_cannot_be_updated_or_deleted() {
    let Some(pg) = app_pool().await else { return };
    let a = tenant();
    let gov = Gov::postgres(pg.clone());
    for n in 0..3 {
        gov.record(Event { tenant: a.clone(), actor: Actor::operator(), action: "test.done".into(), target_type: "t".into(), target_id: n.to_string(), detail: serde_json::json!({"n": n}) })
            .await
            .unwrap();
    }
    let mut tx = pg.tenant(&TenantId::new(&a).unwrap()).await.unwrap();
    let err = sqlx::query("update pricelab.audit_log set detail = '{}' where seq = 2").execute(&mut *tx).await.unwrap_err();
    assert!(err.to_string().contains("permission denied"), "{err}");
    drop(tx);
    let mut tx = pg.tenant(&TenantId::new(&a).unwrap()).await.unwrap();
    let err = sqlx::query("delete from pricelab.audit_log where seq = 2").execute(&mut *tx).await.unwrap_err();
    assert!(err.to_string().contains("permission denied"), "{err}");
    drop(tx);
    // the owner: forced row level security means no tenant, no rows; with the tenant set, the trigger stops it
    let owner = owner_pool().await.unwrap();
    let superuser: bool = sqlx::query_scalar("select rolsuper from pg_roles where rolname = current_user").fetch_one(&owner).await.unwrap();
    if !superuser {
        let n = sqlx::query("update pricelab.audit_log set detail = '{}' where tenant_id = $1").bind(&a).execute(&owner).await.unwrap().rows_affected();
        assert_eq!(n, 0, "the owner with no tenant set sees no audit rows");
    }
    let mut otx = owner.begin().await.unwrap();
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(&a).execute(&mut *otx).await.unwrap();
    let err = sqlx::query("update pricelab.audit_log set detail = '{}' where tenant_id = $1").bind(&a).execute(&mut *otx).await.unwrap_err();
    assert!(err.to_string().contains("append only"), "{err}");
    drop(otx);
    let rows = gov.audit(&a).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(super::audit::verify(&rows).is_ok());
}

/// T5: the app role cannot change the schema
#[tokio::test(flavor = "multi_thread")]
async fn t5_the_app_role_cannot_alter_or_drop() {
    let Some(pg) = app_pool().await else { return };
    for ddl in ["drop table pricelab.kv", "alter table pricelab.kv disable row level security", "create table pricelab.sneaky(x int)", "alter table pricelab.kv no force row level security"] {
        let err = sqlx::query(ddl).execute(pg.pool()).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("must be owner") || msg.contains("permission denied"), "{ddl}: {msg}");
    }
}

/// T4: a transaction needs a tenant id, and an empty one is refused before any query
#[tokio::test(flavor = "multi_thread")]
async fn t4_no_transaction_without_a_tenant() {
    assert!(TenantId::new("").is_err());
    assert!(TenantId::new("   ").is_err());
}

/// the same governed behaviour as SQLite: flags, members, audit chain, isolated per tenant
#[tokio::test(flavor = "multi_thread")]
async fn flags_members_and_audit_work_the_same_on_postgres() {
    let Some(pg) = app_pool().await else { return };
    let gov = Gov::postgres(pg);
    let (a, b) = (tenant(), tenant());
    assert!(!gov.flag_on(Flag::WhatIf, &a).await);
    gov.set_flag(Flag::WhatIf, Scope::Workspace(a.clone()), true, Actor::new("session", &a, "owner")).await.unwrap();
    assert!(gov.flag_on(Flag::WhatIf, &a).await);
    assert!(!gov.flag_on(Flag::WhatIf, &b).await, "another workspace is untouched");
    assert_eq!(gov.session_role(&a).await.unwrap(), Role::Owner);
    let (token, m) = gov.add_member(&a, Role::Viewer, "v", Actor::new("session", &a, "owner")).await.unwrap();
    assert_eq!(gov.find_member(&token).await.unwrap().map(|x| (x.id, x.workspace, x.role)), Some((m.id.clone(), a.clone(), Role::Viewer)));
    assert!(gov.members(&b).await.unwrap().is_empty());
    assert!(!gov.revoke_member(&b, &m.id, Actor::operator()).await.unwrap(), "b cannot revoke a's member");
    assert!(gov.revoke_member(&a, &m.id, Actor::operator()).await.unwrap());
    assert!(gov.find_member(&token).await.unwrap().is_none());
    let rows = gov.audit(&a).await.unwrap();
    assert_eq!(rows.iter().map(|e| e.action.as_str()).collect::<Vec<_>>(), vec!["flag.changed", "member.invited", "member.revoked"]);
    assert!(super::audit::verify(&rows).is_ok());
    assert!(gov.audit(&b).await.unwrap().is_empty());
}

fn envelope(byte: u8) -> super::envelope::Envelope {
    use base64::Engine;
    let key = base64::engine::general_purpose::STANDARD.encode([byte; 32]);
    super::envelope::Envelope { kek: std::sync::Arc::new(super::envelope::LocalKek::from_b64(&key).unwrap()) }
}

/// every text of every tenant row, as the owner inside the tenant (row to text covers every column)
async fn tenant_text(tenant: &str) -> String {
    let owner = owner_pool().await.unwrap();
    let mut tx = owner.begin().await.unwrap();
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(tenant).execute(&mut *tx).await.unwrap();
    let mut all = String::new();
    for t in TENANT_TABLES {
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select x::text from pricelab.{t} x where x.tenant_id = $1"))).bind(tenant).fetch_all(&mut *tx).await.unwrap();
        all.push_str(&rows.join("\n"));
    }
    all
}

/// T6: a pasted Stripe key is sealed under the workspace's data key: no sk_ or rk_ text in any tenant table
#[tokio::test(flavor = "multi_thread")]
async fn t6_no_stripe_key_text_in_any_tenant_table() {
    let Some(pg) = app_pool().await else { return };
    let gov = Gov::postgres(pg.clone()).with_envelope(Some(envelope(3)));
    let a = tenant();
    // built at run time: a made-up key, never a literal a secret scanner would match
    let fake_stripe = [concat!("s", "k_"), "test_", "fixture-not-a-key"].concat();
    let fake_metronome = [concat!("r", "k_"), "test_", "fixture"].concat();
    let json = serde_json::json!({"stripe_key": fake_stripe, "metronome_key": fake_metronome}).to_string();
    gov.put_secret(&a, "connect", &json).await.unwrap();
    crate::db::Db::pg(pg, &a).unwrap().put("analysis", &serde_json::json!({"ok": true})).unwrap();
    let text = tenant_text(&a).await;
    assert!(!text.is_empty(), "the scan saw the tenant's rows");
    assert!(!text.contains("sk_") && !text.contains("rk_"), "a key in the clear: {text}");
    assert_eq!(gov.get_secret(&a, "connect").await.unwrap().as_deref(), Some(json.as_str()));
    // another tenant cannot open it, another master key cannot either
    let b = tenant();
    assert_eq!(gov.get_secret(&b, "connect").await.unwrap(), None);
    assert!(Gov::postgres(gov.pg().unwrap().clone()).with_envelope(Some(envelope(4))).get_secret(&a, "connect").await.is_err());
}

/// T14: after the purge the workspace's rows are gone and its data key is destroyed;
/// another workspace is untouched and the audit log keeps the story
#[tokio::test(flavor = "multi_thread")]
async fn t14_a_purged_workspace_is_unreadable_and_its_data_key_is_gone() {
    let Some(pg) = app_pool().await else { return };
    let gov = Gov::postgres(pg.clone()).with_envelope(Some(envelope(5)));
    let (a, b) = (tenant(), tenant());
    for t in [&a, &b] {
        gov.put_secret(t, "connect", "{\"stripe_key\":\"sealed\"}").await.unwrap();
        crate::db::Db::pg(pg.clone(), t).unwrap().put("analysis", &1).unwrap();
        gov.add_member(t, Role::Viewer, "v", Actor::operator()).await.unwrap();
    }
    gov.request_delete(&a, 0, Actor::new("session", &a, "owner")).await.unwrap();
    assert_eq!(gov.due_deletions(super::now()).await.unwrap().iter().filter(|t| **t == a).count(), 1);
    gov.purge(&a, Actor::system("purge")).await.unwrap();
    assert!(gov.purge(&a, Actor::system("purge")).await.is_err(), "a second server finds it done");
    assert_eq!(gov.get_secret(&a, "connect").await.unwrap(), None);
    let keys: i64 = {
        let mut tx = pg.tenant(&TenantId::new(&a).unwrap()).await.unwrap();
        sqlx::query_scalar("select count(*) from pricelab.tenant_keys").fetch_one(&mut *tx).await.unwrap()
    };
    assert_eq!(keys, 0, "the data key is destroyed");
    assert_eq!(crate::db::Db::pg(pg.clone(), &a).unwrap().get::<i64>("analysis").unwrap(), None);
    assert!(gov.members(&a).await.unwrap().is_empty());
    let left = tenant_text(&a).await;
    assert!(!left.contains("analysis") && !left.contains("\"v\""), "only audit rows are left: {left}");
    let rows = gov.audit(&a).await.unwrap();
    assert_eq!(rows.last().map(|e| e.action.as_str()), Some("workspace.purged"));
    assert!(super::audit::verify(&rows).is_ok());
    // b is untouched
    assert_eq!(gov.get_secret(&b, "connect").await.unwrap().as_deref(), Some("{\"stripe_key\":\"sealed\"}"));
    assert_eq!(crate::db::Db::pg(pg, &b).unwrap().get::<i64>("analysis").unwrap(), Some(1));
}

/// api keys on postgres keep the tenancy binding: the Stripe account and the open state come back
/// as stored, and two keys that share the 12 shown characters each find their own workspace
/// (prefix route, then a constant-time HMAC compare), while a stranger with that prefix finds none
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_keys_keep_their_account_and_open_state_and_shared_prefixes_stay_apart() {
    use crate::keys::{Environment, KeyRecord, Keyring, OrgId, SHOWN_LEN, Scope, WorkspaceId, key_hash};
    const PEPPER: &str = "a-pg-test-pepper-that-is-long-enough-12";
    let Some(pg) = app_pool().await else { return };
    let ring = Keyring::open(crate::db::Db::pg(pg.clone(), crate::platform::SERVER_TENANT).unwrap(), Some(PEPPER.into())).unwrap();
    let (a, b) = (tenant(), tenant());
    let (key, rec) = ring.create(&WorkspaceId::new(&a), Environment::Test, "acct_a", true, &[Scope::Read], "x", 1).unwrap();
    let got = ring.find(&key).unwrap().unwrap();
    assert_eq!((got.id.as_str(), got.workspace.as_str(), got.account.as_str(), got.minted_open), (rec.id.as_str(), a.as_str(), "acct_a", true));

    let twin = format!("{}{}", &key[..SHOWN_LEN], "Q".repeat(key.len() - SHOWN_LEN));
    let twin_rec = KeyRecord {
        id: "key_twin".into(),
        org: OrgId::local(),
        workspace: WorkspaceId::new(&b),
        name: "twin".into(),
        prefix: rec.prefix.clone(),
        environment: Environment::Test,
        scopes: vec![Scope::Read],
        created_at: 2,
        last_used_at: None,
        revoked_at: None,
        account: "acct_b".into(),
        minted_open: false,
    };
    crate::keys_pg::insert(&pg, &twin_rec, &key_hash(PEPPER.as_bytes(), &twin), "read").unwrap();
    let found = |k: &str| ring.find(k).unwrap().map(|r| (r.workspace.as_str().to_string(), r.account));
    assert_eq!(found(&key), Some((a.clone(), "acct_a".to_string())));
    assert_eq!(found(&twin), Some((b.clone(), "acct_b".to_string())));
    assert_eq!(found(&format!("{}{}", &key[..SHOWN_LEN], "R".repeat(key.len() - SHOWN_LEN))), None);
    // the wrong pepper matches nothing
    let other = Keyring::open(crate::db::Db::pg(pg.clone(), crate::platform::SERVER_TENANT).unwrap(), Some("another-pepper-that-is-long-enough-1234".into())).unwrap();
    assert!(other.find(&key).unwrap().is_none());
}

/// the accounts store is shared by every server on postgres: retiring a workspace (closed record
/// written, session removed) lands there in one step, and a token refresh's compare-and-set
/// refuses a write when another writer changed the record after it was read
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_postgres_retirement_and_compare_and_set_land_in_the_shared_store() {
    let Some(pg) = app_pool().await else { return };
    let tenant = format!("t_{}", uuid::Uuid::new_v4().simple());
    let one = crate::db::Db::pg(pg.clone(), &tenant).unwrap();
    let other = crate::db::Db::pg(pg, &tenant).unwrap();
    one.put("session:w", &"acct_1".to_string()).unwrap();
    one.put_and_del("closed:w", &1_i64, "session:w").unwrap();
    assert_eq!(other.get::<i64>("closed:w").unwrap(), Some(1), "another server sees the retirement");
    assert_eq!(other.get::<String>("session:w").unwrap(), None, "and the session gone");

    one.put("acct", &"v1".to_string()).unwrap();
    // both read v1; the first write wins, the second sees v2 and writes nothing
    assert!(one.put_if("acct", |n: Option<String>| n.as_deref() == Some("v1"), &"v2".to_string()).unwrap());
    assert!(!other.put_if("acct", |n: Option<String>| n.as_deref() == Some("v1"), &"stale".to_string()).unwrap());
    assert_eq!(other.get::<String>("acct").unwrap().as_deref(), Some("v2"));
}
