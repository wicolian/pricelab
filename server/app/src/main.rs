mod alert;
mod audr;
mod api;
mod config;
mod crash;
mod context;
mod db;
mod demopay;
mod emails;
mod init;
mod levers;
mod invoice;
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
    // init runs in the person's own project: read only that folder's .env
    if cmd != "init" {
        let _ = dotenvy::from_filename("../.env");
    }
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "pricelab=info,tower_http=warn".into()),
        )
        .init();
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
    let db = db::Db::open(&cfg.db_path)?;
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
        return serve(cfg, db).await;
    }
    // the default seed writes the fictional pipwick business to the local database only and
    // makes no Stripe call. `seed --stripe` builds it in the Stripe sandbox instead
    let stripe_seed = std::env::args().skip(2).any(|a| a == "--stripe");
    if cmd == "seed" && !stripe_seed {
        return local_seed(&db);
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
        other => anyhow::bail!("unknown command {other}. use: serve | init | licence | setup | seed [--stripe] | sync | mirror | enterprise"),
    }
}

/// `pricelab seed`: pipwick in the local database, then what the margin check and the five
/// money levers find in it, read back the way the app reads it
fn local_seed(db: &db::Db) -> Result<()> {
    println!("seed: building pipwick, a fictional AI coding assistant, in the local database only (no Stripe calls)");
    let snap = seed::local(db, chrono::Utc::now().timestamp())?;
    let a = margin::analyse(&snap, db)?;
    db.put("analysis", &a)?;
    println!(
        "seed: {} customers, {} months of 30 days to {}, ${:.0} billed, ${:.0} ai cost, {}% gross margin, {} losing money",
        a.totals.customers,
        snap.windows.len(),
        chrono::DateTime::from_timestamp(snap.as_of, 0).map(|d| d.format("%-d %b %Y").to_string()).unwrap_or_default(),
        a.totals.billed_cents as f64 / 100.0,
        a.totals.cost_cents as f64 / 100.0,
        a.totals.margin_pct,
        a.totals.loss_customers
    );
    let target = api::target_margin_of(db);
    let (stored, money) = levers::run_local(db, target).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("levers: target margin {target}%, {} findings, {} stripe calls", stored.report.findings.len(), stored.stripe_calls);
    for line in &money.levers {
        let found: i64 = stored.report.findings.iter().filter(|f| f.lever == line.lever).map(|f| f.found_cents).sum();
        println!(
            "levers: {} {:<46} {:?}: {} findings, {} customers, found ${:.2}, counted ${:.2} over the 90 days",
            line.code,
            line.name,
            line.checked,
            line.findings,
            line.customers,
            found as f64 / 100.0,
            line.trailing_cents.unwrap_or(0) as f64 / 100.0
        );
    }
    println!("levers: money found: {}", money.headline);
    println!("seed: done. with a Stripe sandbox key set, `pricelab serve` shows this data until the next sync; `pricelab seed --stripe` builds the same business in that sandbox");
    Ok(())
}

async fn serve(cfg: config::Config, db: db::Db) -> Result<()> {
    let mut workspaces = std::collections::HashMap::new();
    let mut billing = None;
    // visitor workspaces do not survive a restart: their keys were only in memory
    let ws_dir = std::path::Path::new(&cfg.db_path).parent().map(|p| p.join("ws"));
    if let Some(dir) = ws_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    // on a public demo the server's own workspace is view only and bills nobody:
    // visitors who connect their own sandbox are billed in that sandbox
    let mut default_cfg = cfg.clone();
    if cfg.default_readonly {
        default_cfg.self_billing = false;
    }
    let default_ws = match &cfg.stripe_key {
        Some(_) => match api::make_ws(api::DEFAULT_WS, default_cfg, db.clone(), false).await {
            Ok(ws) => Some(ws),
            Err(e) => {
                tracing::error!("STRIPE_SECRET_KEY did not work ({e:#}). starting empty, connect from the ui");
                None
            }
        },
        None => None,
    };
    if let Some(ws) = default_ws {
        if !cfg.default_readonly {
            billing = Some((ws.st.clone(), db.clone()));
        }
        workspaces.insert(api::DEFAULT_WS.to_string(), std::sync::Arc::new(ws));
    } else {
        tracing::info!("no default workspace: people connect their own sandbox from the ui");
    }
    let data = std::path::Path::new(&cfg.db_path).parent().map(|p| p.display().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| ".".into());
    let vault = vault::Vault::from_env().map(std::sync::Arc::new);
    let oauth = oauth::Setup::from_env();
    if !oauth.ready(vault.is_some()) {
        tracing::info!("Continue with Stripe is off: set PRICELAB_TOKEN_KEY and PRICELAB_STRIPE_READER_APP_URL to turn it on");
    }
    // on the public demo the server's own account is look-only, so it is never where visitors are billed
    let app = api::App {
        base: cfg.clone(),
        workspaces: std::sync::Arc::new(std::sync::RwLock::new(workspaces)),
        billing,
        accounts: db::Db::open(&format!("{data}/accounts.db"))?,
        vault,
        oauth,
        slack: finance::Setup::from_env(),
        demo_limits: std::sync::Arc::new(demopay::Limits::default()),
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
                        Ok(a) => tracing::info!("weekly margin check for {}: {}", ws.id, a.alarm.headline),
                        Err(e) => tracing::warn!("weekly margin check failed for {}: {e:#}", ws.id),
                    }
                }
                api::weekly_alert(&weekly, &ws).await;
            }
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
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
