mod activity;
mod config;
mod db;
mod metronome;
mod rng;
mod seed;
mod stripe;

use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::from_filename("../.env");
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "pricelab=info".into()),
        )
        .init();
    let cfg = config::Config::from_env()?;
    let db = db::Db::open(&cfg.db_path)?;
    let metronome = cfg.metronome_key.clone().map(metronome::Metronome::new);
    let key = cfg
        .stripe_key
        .clone()
        .ok_or_else(|| anyhow::anyhow!("STRIPE_SECRET_KEY is missing. copy .env.example to .env and add a sandbox secret key"))?;
    let st = stripe::Stripe::new(key, cfg.stripe_account.clone())?;
    match std::env::args().nth(1).as_deref().unwrap_or("seed") {
        "seed" => {
            let say: seed::Progress = std::sync::Arc::new(|line: String| println!("{line}"));
            seed::run(st, db, metronome, say).await
        }
        other => anyhow::bail!("unknown command {other}. use: seed"),
    }
}
