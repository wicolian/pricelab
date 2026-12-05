mod alert;
mod audr;
mod api;
mod config;
mod crash;
mod context;
mod csv_billing;
mod db;
mod db_pg;
#[cfg(test)]
mod db_pg_tests;
mod keys_pg;
mod demopay;
mod emails;
mod init;
mod levers;
mod invoice;
mod keys;
mod llm;
mod margin;
mod mcp;
mod playground;
mod pricing;
mod replay;
mod reset;
mod seed;
mod enterprise;
mod finance;
mod oauth;
mod ontology;
mod guard;
mod harness;
mod outcome;
mod platform;
mod vault;
mod webhook;
mod sources;
mod switch;
mod sync;

// the pure parts live in pricelab-core, the outside systems in pricelab-connect.
// the server keeps the same module names, so every crate:: path still reads the same.
use pricelab_connect::{activity, fetch, licence, metronome, stripe};
use pricelab_core::{explain, local, rng};

use anyhow::Result;
use std::time::Duration;
use tower_http::services::{ServeDir, ServeFile};

#[tokio::main]
async fn main() -> Result<()> {
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "serve".into());
    // the /v1 OpenAPI document, the same bytes GET /v1/openapi.json serves
    if cmd == "openapi" {
        print!("{}", api::v1::openapi::spec_json());
        return Ok(());
    }
    // init runs in the person's own project: read only that folder's .env
    if cmd != "init" {
        let _ = dotenvy::from_filename("../.env");
    }
    let _ = dotenvy::dotenv();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "pricelab=info,tower_http=warn".into());
    // PRICELAB_LOG_FORMAT=json: one json object per line, for a log service. unset: the same text as before
    if std::env::var("PRICELAB_LOG_FORMAT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("json")) {
        tracing_subscriber::fmt().json().with_current_span(false).with_env_filter(filter).init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
    let cfg = config::Config::from_env()?;
    if cmd == "init" {
        let args: Vec<String> = std::env::args().skip(2).collect();
        let Some(opts) = init::parse(&args)? else {
            print!("{}", init::HELP);
            return Ok(());
        };
        if let Some(dir) = std::path::Path::new(&cfg.db_path).parent() {
            std::fs::create_dir_all(dir)?;
        }
        let db = db::Db::open(&cfg.db_path)?;
        if let Err(e) = init::run(cfg, db, opts).await {
            eprintln!("\npricelab init stopped: {}", init::redact(&format!("{e:#}")));
            std::process::exit(1);
        }
        return Ok(());
    }
    if cmd == "licence" {
        // pricelab licence [acct_id]: what this server's licence allows, checked the same way the server does
        let account = std::env::args().nth(2).unwrap_or_default();
        let now = chrono::Utc::now().timestamp();
        let res = match licence::configured() {
            None => Err(licence::LicenceError::Missing),
            Some(t) => licence::verify(&t, now).and_then(|l| if account.is_empty() || l.covers(&account) { Ok(l) } else { Err(licence::LicenceError::OtherAccount(account.clone())) }),
        };
        match res {
            Ok(l) => println!(
                "licence {} for {}: plan {}, accounts {}, valid until {}",
                l.id,
                l.licensee,
                l.plan,
                l.accounts.join(", "),
                chrono::DateTime::from_timestamp(l.expires_at, 0).map(|d| d.format("%-d %b %Y").to_string()).unwrap_or_default()
            ),
            Err(e) => {
                eprintln!("{e}.");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    if cmd == "migrate" {
        // pricelab migrate: the postgres tables, as the owner role. the server itself never runs ddl
        let url = std::env::var(platform::pg::MIGRATE_URL_ENV)
            .ok()
            .filter(|u| !u.trim().is_empty())
            .or_else(platform::pg::database_url)
            .ok_or_else(|| anyhow::anyhow!("set {} (the owner's url) to run the migrations", platform::pg::MIGRATE_URL_ENV))?;
        platform::pg::Pg::migrate(&url).await?;
        println!("migrations: done ({} known)", platform::pg::MIGRATOR.iter().count());
        return Ok(());
    }
    let csv = csv_billing::source_mode()?;
    if csv {
        anyhow::ensure!(cmd == "serve", "Use the /v1 imports and /v1/sync for a CSV workspace");
        anyhow::ensure!(
            std::env::var("PRICELAB_INGEST_TOKEN").is_ok_and(|token| !token.trim().is_empty()),
            "Set PRICELAB_INGEST_TOKEN before starting a CSV workspace"
        );
    }
    // PRICELAB_DATABASE_URL set: every store is postgres, the server keeps nothing on disk
    let pg = match platform::pg::database_url() {
        Some(url) => {
            let pg = platform::pg::Pg::connect(&url, platform::pg::pool_size()).await?;
            pg.check_schema().await?;
            tracing::info!("store: postgres (as the app role, row level security on)");
            Some(pg)
        }
        None => None,
    };
    let db = match &pg {
        Some(p) => db::Db::pg(p.clone(), api::DEFAULT_WS)?,
        None => db::Db::open(&cfg.db_path)?,
    };
    if !csv {
        anyhow::ensure!(
            db.get::<serde_json::Value>(csv_billing::STORE)?.is_none(),
            "This database holds CSV billing. Use PRICELAB_BILLING_SOURCE=csv or a different database"
        );
    }
    let mut spend_policy = db.spend_policy()?;
    spend_policy.collectors = if cfg.default_readonly {
        Default::default()
    } else {
        let file = sources::load_config(&sources::config_path()).ok().flatten();
        sources::configured_collectors(file.as_ref(), &sources::workspace_sources(api::DEFAULT_WS, &cfg))
    };
    sources::update_spend_policy(&db, &spend_policy)?;
    let metronome = cfg.metronome_key.clone().map(metronome::Metronome::new);
    if cmd == "serve" {
        return serve(cfg, db, pg, csv).await;
    }
    let key = cfg
        .stripe_key
        .clone()
        .ok_or_else(|| anyhow::anyhow!("STRIPE_SECRET_KEY is missing. copy .env.example to .env and add a sandbox secret key"))?;
    let st = stripe::Stripe::new(key, cfg.stripe_account.clone())?;
    match cmd.as_str() {
        "seed" => {
            let say: seed::Progress = std::sync::Arc::new(|line: String| println!("{line}"));
            seed::run(st.clone(), db.clone(), metronome, say).await?;
            println!("seed: reading it back the way the app will");
            let snap = sync::run(&sync::stripe_billing(&st, &cfg), &db).await?;
            let a = margin::analyse(&snap, &db)?;
            db.put("analysis", &a)?;
            println!(
                "seed: {} customers, ${:.0} billed, ${:.0} ai cost, {}% gross margin, {} losing money",
                a.totals.customers,
                a.totals.billed_cents as f64 / 100.0,
                a.totals.cost_cents as f64 / 100.0,
                a.totals.margin_pct,
                a.totals.loss_customers
            );
            Ok(())
        }
        "setup" => {
            // everything pricelab needs in a fresh sandbox, idempotent: the revenue-share meter and price,
            // the enterprise payment links, and the webhook endpoint for its own billing
            let (meter, price) = outcome::catalog(&st).await?;
            println!("revenue share: meter {meter}, price {price}");
            let (run_meter, run_price) = crash::run_catalog(&st).await?;
            println!("crash test runs: meter {run_meter}, price {run_price}");
            let links = enterprise::links(&st, &db).await?;
            println!("payment links: monthly {} annual {}", links["monthly"].as_str().unwrap_or(""), links["annual"].as_str().unwrap_or(""));
            if cfg.public_url.starts_with("https://") {
                let url = format!("{}/api/stripe/webhook", cfg.public_url.trim_end_matches('/'));
                let (id, secret) = outcome::webhook(&st, &url, false).await?;
                match secret {
                    Some(w) => println!("webhook {id} created. set STRIPE_WEBHOOK_SECRET={w} on the server"),
                    None => println!("webhook {id} updated with {} events", outcome::WEBHOOK_EVENTS.len()),
                }
            } else {
                println!("webhook skipped: PUBLIC_URL is not https ({})", cfg.public_url);
            }
            Ok(())
        }
        "sync" => {
            let snap = sync::run(&sync::stripe_billing(&st, &cfg), &db).await?;
            let a = margin::analyse(&snap, &db)?;
            db.put("analysis", &a)?;
            println!("{}", serde_json::to_string_pretty(&a.totals)?);
            Ok(())
        }
        "enterprise" => {
            // the enterprise payment links in stripe, and its contract terms in metronome
            let links = enterprise::links(&st, &db).await?;
            println!("payment links: monthly {} annual {}", links["monthly"].as_str().unwrap_or(""), links["annual"].as_str().unwrap_or(""));
            if let Some(m) = metronome {
                let v = enterprise::metronome_setup(&m).await?;
                println!("metronome: rate card {} contract {} for {}", v["rate_card"]["rate_card_id"].as_str().unwrap_or(""), v["contract_id"].as_str().unwrap_or(""), v["customer_id"].as_str().unwrap_or(""));
            }
            Ok(())
        }
        "mirror" => {
            let m = metronome.ok_or_else(|| anyhow::anyhow!("set METRONOME_API_KEY first"))?;
            let costs = db.costs_raw(chrono::Utc::now().timestamp() - 30 * 86_400)?;
            let n = seed::mirror_to_metronome(&m, &costs, chrono::Utc::now().timestamp()).await?;
            println!("mirrored {n} cost events into the metronome cost ledger");
            Ok(())
        }
        other => anyhow::bail!("unknown command {other}. use: serve | init | licence | migrate | setup | seed | sync | mirror | enterprise"),
    }
}

fn recover_switches(accounts: &db::Db, dir: &std::path::Path) -> Result<()> {
    let recover = |db: &db::Db| api::v1::act::recover(db).map_err(|error| anyhow::anyhow!("{}", error.message));
    if !dir.exists() {
        return Ok(());
    }
    // Signed-in workspaces have a sealed OAuth session and can be restored. Pasted keys
    // lived in memory, so discard their old databases as before.
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some((id, suffix)) = name.to_str().and_then(|name| name.split_once(".db")) else { continue };
        if !matches!(suffix, "" | "-wal" | "-shm") || uuid::Uuid::parse_str(id).is_err() || !entry.file_type()?.is_file() {
            continue;
        }
        if accounts.get::<String>(&oauth::session_key(id))?.is_some() {
            if suffix.is_empty() {
                recover(&db::Db::open(&entry.path().to_string_lossy())?)?;
            }
        } else {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

async fn serve(cfg: config::Config, db: db::Db, pg: Option<platform::pg::Pg>, csv: bool) -> Result<()> {
    let mut workspaces = std::collections::HashMap::new();
    let mut billing = None;
    let data = api::data_dir(&cfg);
    let accounts = match &pg {
        Some(p) => db::Db::pg(p.clone(), platform::SERVER_TENANT)?,
        None => db::Db::open(&format!("{data}/accounts.db"))?,
    };
    // on postgres other servers may be serving the visitor workspaces, so nothing is removed here
    if pg.is_none() {
        recover_switches(&accounts, &std::path::Path::new(&data).join("ws"))?;
    }
    // on a public demo the server's own workspace is view only and bills nobody:
    // visitors who connect their own sandbox are billed in that sandbox
    let mut default_cfg = cfg.clone();
    if cfg.default_readonly {
        default_cfg.self_billing = false;
    }
    let default_ws = if csv {
        Some(api::make_csv_ws(api::DEFAULT_WS, default_cfg, db.clone(), false)?)
    } else {
        match &cfg.stripe_key {
            Some(_) => match api::make_ws(api::DEFAULT_WS, default_cfg, db.clone(), false).await {
                Ok(ws) => Some(ws),
                Err(e) => {
                    tracing::error!("STRIPE_SECRET_KEY did not work ({e:#}). starting empty, connect from the ui");
                    None
                }
            },
            None => None,
        }
    };
    if let Some(ws) = default_ws {
        if !cfg.default_readonly && !csv {
            billing = Some((ws.st.clone(), db.clone()));
        }
        workspaces.insert(api::DEFAULT_WS.to_string(), std::sync::Arc::new(ws));
    } else {
        tracing::info!("no default workspace: people connect their own sandbox from the ui");
    }
    let vault = vault::Vault::from_env().map(std::sync::Arc::new);
    let oauth = oauth::Setup::from_env();
    if !oauth.ready(vault.is_some()) {
        tracing::info!("Continue with Stripe is off: set PRICELAB_TOKEN_KEY and PRICELAB_STRIPE_READER_APP_URL to turn it on");
    }
    let keys = keys::Keyring::open(accounts.clone(), std::env::var(keys::PEPPER_ENV).ok())?;
    if !keys.enabled() {
        tracing::info!("workspace api keys are off: set {} (32 or more random characters) to turn them on", keys::PEPPER_ENV);
    }
    let master = platform::envelope::LocalKek::from_env()?;
    let gov = match pg {
        Some(p) => {
            tracing::info!("on postgres the stores that are SQLite only stay off: the webhooks_out, approvals and mcp_write flags, Idempotency-Key on /v1 writes, and api keys with write scopes");
            if master.is_none() {
                tracing::info!("no {}: pasted keys stay in this server's memory only, so a visitor workspace lives on one server", platform::envelope::MASTER_KEY_ENV);
            }
            platform::Gov::postgres(p).with_envelope(master.map(|k| platform::envelope::Envelope { kek: std::sync::Arc::new(k) }))
        }
        None => platform::Gov::sqlite(accounts.clone())?,
    }
    .with_limits(platform::limits::LimitConfig::from_env());
    // read as before: any value, even empty, is the token
    let ingest_token = std::env::var("PRICELAB_INGEST_TOKEN").ok();
    if ingest_token.is_some() {
        tracing::info!("PRICELAB_INGEST_TOKEN is set: the legacy ingest path. it reaches the server's own workspace only; apps should move to workspace api keys (/api/keys)");
    }
    if keys.enabled() && ingest_token.is_none() {
        tracing::warn!("api keys are on but PRICELAB_INGEST_TOKEN is not set: anyone who can reach this server can make keys for its own workspace. set PRICELAB_INGEST_TOKEN; keys made before it is set stop working then");
    }
    // on the public demo the server's own account is look-only, so it is never where visitors are billed
    let app = api::App {
        base: cfg.clone(),
        workspaces: std::sync::Arc::new(std::sync::RwLock::new(workspaces)),
        billing,
        accounts,
        vault,
        oauth,
        slack: finance::Setup::from_env(),
        demo_limits: std::sync::Arc::new(demopay::Limits::default()),
        keys: std::sync::Arc::new(keys),
        ingest_token,
        gov,
    };
    // keep signed-in Stripe connections fresh (access tokens last an hour)
    let refresher = app.clone();
    tokio::spawn(async move {
        loop {
            api::refresh_tokens(&refresher).await;
            tokio::time::sleep(Duration::from_secs(300)).await;
        }
    });
    // the public demo builds its results once at start, so visitors never wait or spend
    if cfg.default_readonly {
        if let Some(ws) = app.workspaces.read().unwrap().get(api::DEFAULT_WS).cloned() {
            tokio::spawn(api::warm_up(ws));
        }
    }
    // drop idle visitor workspaces, so their keys do not sit in memory
    let reaper = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(600)).await;
            api::drop_idle(&reaper);
        }
    });
    // hard delete workspaces whose delete grace period is over. each runs as a job with its tenant id
    let purger = app.clone();
    tokio::spawn(async move {
        loop {
            match api::workspace_routes::purge_due(&purger).await {
                Ok(0) => {}
                Ok(n) => tracing::info!("purged {n} deleted workspaces"),
                Err(e) => tracing::warn!("delete queue read failed: {e:#}"),
            }
            // a workspace that another server closed or purged leaves this server's memory too
            api::drop_closed(&purger);
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    });
    // weekly margin check
    let weekly = app.clone();
    tokio::spawn(async move {
        loop {
            let all: Vec<_> = weekly.workspaces.read().unwrap().values().cloned().collect();
            for ws in all {
                let stale = ws
                    .db
                    .get::<sync::Snapshot>("snapshot")
                    .ok()
                    .flatten()
                    .map(|s| chrono::Utc::now().timestamp() - s.synced_at > 7 * 86_400)
                    .unwrap_or(false);
                if stale {
                    match api::do_sync(&weekly, &ws).await {
                        Ok(a) => tracing::info!("weekly margin check for {}: {}", crate::platform::handle(&ws.id), a.alarm.headline),
                        Err(e) => tracing::warn!("weekly margin check failed for {}: {e:#}", crate::platform::handle(&ws.id)),
                    }
                }
                api::weekly_alert(&weekly, &ws).await;
            }
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
    // signed outgoing webhooks and the weekly digest (each does nothing while its flag is off)
    api::v1::webhooks::spawn(app.clone());
    api::v1::digest::spawn(app.clone());
    // provider cost from pricelab.config.json, read again on its schedule (never on the public demo)
    if !cfg.default_readonly {
        if let Ok(Some(file)) = sources::load_config(&sources::config_path()) {
            init::start_collection(app.workspaces.clone(), file);
        }
    }
    let index = format!("{}/index.html", cfg.web_dir);
    let router = api::router(app)
        .fallback_service(ServeDir::new(&cfg.web_dir).fallback(ServeFile::new(index)));
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let addr = format!("{host}:{}", cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("pricelab on http://{addr}");
    axum::serve(listener, router).await?;
    Ok(())
}
