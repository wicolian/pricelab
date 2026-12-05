//! `pricelab init`: find the billing and ai cost data, work out which stripe
//! customer each dollar of ai cost belongs to, and set up collection. read only
//! toward every service; the only files it writes are pricelab.config.json (no
//! keys in it), the local database and .pricelab/audit.log.

use crate::sources::{self, code, mapping, providers::Cred, FileConfig, KeyRef, MappingCfg, Provider, SourceCfg, SourceView, StripeCfg, SyncCfg, DAY};
use crate::{activity, config::Config, db::Db, metronome::Metronome, stripe::Stripe, sync};
use anyhow::{anyhow, bail, Context, Result};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

pub const AUDIT_FILE: &str = ".pricelab/audit.log";
const OWNER: &str = "init";

#[derive(Debug, Clone)]
pub struct Opts {
    pub yes: bool,
    pub dry_run: bool,
    pub days: u32,
    pub config: PathBuf,
    pub accept_suggestions: bool,
    pub scan: bool,
    pub pricing_url: Option<String>,
    pub competitors: Vec<String>,
}

pub const HELP: &str = "pricelab init: connect your billing and AI cost data

  pricelab init [options]

Reads Stripe, Metronome and your AI providers' usage and cost APIs, works out
which Stripe customer each dollar of AI cost belongs to, writes
pricelab.config.json (no keys in it) and stores a first backfill locally.
Read only: pricelab never creates or changes anything at Stripe, Metronome
or a provider. Every outside call is logged to .pricelab/audit.log.

Options
  --yes                 no questions; use keys from the environment and .env
  --dry-run             read and show everything, write nothing
  --days <n>            how far back to backfill (default 90, max 365)
  --config <path>       config file (default pricelab.config.json)
  --accept-suggestions  with --yes: apply the model's mapping suggestions
  --no-scan             do not look for AI SDK calls in this folder
  --pricing-url <url>   your public pricing page, read to explain the pricing models
  --competitor <url>    a competitor's pricing page (up to 3, repeat the option)

Keys it looks for
  STRIPE_SECRET_KEY            a restricted test key with read access (see below)
  METRONOME_API_KEY            optional
  OPENAI_ADMIN_KEY             OpenAI Admin key with api.usage.read
  ANTHROPIC_ADMIN_KEY          Anthropic Admin API key
  OPENROUTER_MANAGEMENT_KEY    OpenRouter management key (or OPENROUTER_API_KEY)
  AI_GATEWAY_API_KEY           Vercel AI Gateway key
  LITELLM_MASTER_KEY           LiteLLM proxy key, with LITELLM_BASE_URL
  LLM_API_KEY                  optional, to suggest matches the rules cannot make
";

pub fn parse(args: &[String]) -> Result<Option<Opts>> {
    let mut o = Opts { yes: false, dry_run: false, days: 90, config: sources::config_path(), accept_suggestions: false, scan: true, pricing_url: None, competitors: vec![] };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--yes" | "-y" => o.yes = true,
            "--dry-run" => o.dry_run = true,
            "--accept-suggestions" => o.accept_suggestions = true,
            "--no-scan" => o.scan = false,
            "--days" => {
                let v = it.next().ok_or_else(|| anyhow!("--days needs a number, for example --days 90"))?;
                o.days = v.parse().map_err(|_| anyhow!("--days needs a number from 1 to 365, got {v}"))?;
                if !(1..=365).contains(&o.days) {
                    bail!("--days needs a number from 1 to 365, got {v}");
                }
            }
            "--pricing-url" => o.pricing_url = Some(it.next().ok_or_else(|| anyhow!("--pricing-url needs an address"))?.clone()),
            "--competitor" => {
                o.competitors.push(it.next().ok_or_else(|| anyhow!("--competitor needs an address"))?.clone());
                if o.competitors.len() > 3 {
                    bail!("up to 3 competitors");
                }
            }
            "--config" => o.config = it.next().ok_or_else(|| anyhow!("--config needs a path"))?.into(),
            "-h" | "--help" | "help" => return Ok(None),
            other => bail!("unknown option {other}. Run pricelab init --help"),
        }
    }
    Ok(Some(o))
}

// ---------- terminal output ----------

struct Term {
    color: bool,
    interactive: bool,
}

impl Term {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn step(&self, n: u32, title: &str) {
        println!("\n{}", self.paint("1", &format!("{n}. {title}")));
    }
    fn status(&self, state: &str, name: &str, detail: &str) {
        let (mark, code) = match state {
            "connected" | "ok" => ("ok  ", "32"),
            "denied" | "error" => ("fail", "31"),
            "not_supported" => ("n/a ", "2"),
            "skip" | "not_set" => ("skip", "2"),
            _ => ("..  ", "33"),
        };
        println!("   {} {:<20} {}", self.paint(code, mark), name, detail);
    }
    fn note(&self, s: &str) {
        println!("   {}", self.paint("2", s));
    }
    fn next(&self, s: &str) {
        if !s.is_empty() {
            println!("        {} {s}", self.paint("36", "next:"));
        }
    }
    fn ask(&self, q: &str, default_yes: bool) -> bool {
        if !self.interactive {
            return default_yes;
        }
        print!("   {q} {} ", if default_yes { "[Y/n]" } else { "[y/N]" });
        let _ = std::io::stdout().flush();
        let mut s = String::new();
        let _ = std::io::stdin().lock().read_line(&mut s);
        match s.trim().to_lowercase().as_str() {
            "" => default_yes,
            "y" | "yes" => true,
            _ => false,
        }
    }
    /// a plain prompt; empty means skip
    fn line(&self, q: &str) -> Option<String> {
        if !self.interactive {
            return None;
        }
        print!("   {q} (enter to skip): ");
        let _ = std::io::stdout().flush();
        let mut s = String::new();
        let _ = std::io::stdin().lock().read_line(&mut s);
        let v = s.trim().to_string();
        (!v.is_empty()).then_some(v)
    }
    /// a masked prompt; empty means skip
    fn secret(&self, q: &str) -> Option<String> {
        if !self.interactive {
            return None;
        }
        let v = rpassword::prompt_password(format!("   {q} (input hidden, enter to skip): ")).ok()?;
        let v = v.trim().to_string();
        (!v.is_empty()).then_some(v)
    }
}

/// what kind of key it is, never the key itself
fn key_kind(k: &str) -> &'static str {
    let k = k.trim();
    if k.starts_with("rk") && k.contains("_test_") {
        "restricted test key"
    } else if k.starts_with("sk_test_") {
        "secret test key"
    } else if k.contains("_live_") {
        "live key"
    } else if k.starts_with("sk-admin-") || k.starts_with("sk-ant-admin") {
        "admin key"
    } else if k.starts_with("sk-proj-") || k.starts_with("sk-ant-api") || k.starts_with("sk-ant-usr") {
        "project or inference key"
    } else {
        "key"
    }
}

const STRIPE_SCOPES: &str = "Make a restricted key in the Stripe Dashboard: Developers, API keys, Create restricted key.
   Give it Read on these and None on everything else:
     Customers, Subscriptions, Invoices, Products, Prices, Billing meters, Test clocks
     Accounts (optional: only for the account name)
   pricelab runs on sandbox and test keys only and refuses live keys.";

fn usd(m: i64) -> String {
    let v = m as f64 / 1e6;
    if v.abs() >= 1000.0 {
        format!("${:.0}", v)
    } else {
        format!("${v:.2}")
    }
}

pub use pricelab_connect::secret::{has_userinfo, redact};

// ---------- the run ----------

pub async fn run(cfg: Config, db: Db, o: Opts) -> Result<()> {
    let t = Term { color: std::io::stdout().is_terminal() && std::env::var("NO_COLOR").is_err(), interactive: !o.yes && std::io::stdin().is_terminal() };
    activity::audit_to(std::path::Path::new(AUDIT_FILE)).with_context(|| format!("could not open {AUDIT_FILE} for the audit log"))?;
    println!("{}", t.paint("1", "pricelab init: connect your data"));
    t.note("Read only. Keys stay on this machine and are never printed or written to a file.");
    t.note(&format!("Every outside call is logged to {AUDIT_FILE}.{}", if o.dry_run { " Dry run: nothing is written." } else { "" }));
    if !o.yes && !t.interactive {
        t.note("No terminal attached: running without questions, as with --yes.");
    }
    let existing = sources::load_config(&o.config)?;
    if existing.is_some() {
        t.note(&format!("Found {}. Its rules are kept; this run adds to them.", o.config.display()));
    }

    // 1. discover keys
    t.step(1, "Find keys");
    let stripe_env = existing.as_ref().map(|c| c.stripe.key_env.clone()).unwrap_or_else(|| "STRIPE_SECRET_KEY".into());
    let mut stripe_key = sources::env_key(&[stripe_env.as_str()]).map(|(_, v)| v);
    match &stripe_key {
        Some(k) => t.status("ok", "Stripe", &format!("{} from {stripe_env}", key_kind(k))),
        None => {
            t.status("skip", "Stripe", &format!("{stripe_env} is not set"));
            println!("   {STRIPE_SCOPES}");
            stripe_key = t.secret("Paste the Stripe key");
        }
    }
    let Some(stripe_key) = stripe_key else {
        bail!("pricelab needs a Stripe key. Set {stripe_env} in your environment or .env to a restricted test key, then run pricelab init again");
    };
    if stripe_key.starts_with("sk_test_") {
        t.next("This is a full secret key. pricelab only reads and refuses any write, but a restricted key with only Read access is safer.");
    }
    let metronome_key = sources::env_key(&["METRONOME_API_KEY"]).map(|(_, v)| v);
    t.status(if metronome_key.is_some() { "ok" } else { "skip" }, "Metronome", if metronome_key.is_some() { "key from METRONOME_API_KEY" } else { "METRONOME_API_KEY is not set (optional)" });

    let mut creds: Vec<Cred> = vec![];
    for p in Provider::ALL {
        if let Some(why) = p.unsupported() {
            let short = why.split(". ").next().unwrap_or(why);
            t.status("not_supported", p.name(), &format!("{short}."));
            continue;
        }
        let from_cfg = existing.as_ref().and_then(|c| c.sources.iter().find(|s| s.provider == p));
        let names: Vec<&str> = match from_cfg {
            Some(s) => vec![s.key_env.as_str()],
            None => p.key_envs().to_vec(),
        };
        let base_url = from_cfg.and_then(|s| s.base_url.clone()).or_else(|| if p == Provider::Litellm { sources::env_key(&["LITELLM_BASE_URL"]).map(|(_, v)| v) } else { None });
        match sources::env_key(&names) {
            Some((name, key)) => {
                t.status("ok", p.name(), &format!("{} from {name}", key_kind(&key)));
                creds.push(Cred { provider: p, key, from: name, one_time: false, base_url });
            }
            None => {
                t.status("skip", p.name(), &format!("{} is not set", names[0]));
                if t.interactive {
                    if let Some(key) = t.secret(&format!("{} key ({})", p.name(), p.key_hint())) {
                        creds.push(Cred { provider: p, key, from: "pasted".into(), one_time: true, base_url });
                    }
                }
            }
        }
    }

    // 2. connect and read
    t.step(2, "Connect and read");
    let now = chrono::Utc::now().timestamp();
    let to = now;
    let from = sources::day_of(now - o.days as i64 * DAY);
    let st = Stripe::new(stripe_key, cfg.stripe_account.clone())?.owned_by(OWNER).read_only();
    let mut snap = sync::run(&sync::stripe_billing(&st, &cfg), &db).await.map_err(|e| {
        anyhow!("Stripe refused the read: {e:#}\n   next: check the key and give it Read on Customers, Subscriptions, Invoices, Products, Prices, Billing meters and Test clocks")
    })?;
    let stripe_view = sources::stripe_view(&snap);
    t.status("connected", "Stripe", &stripe_view.detail);
    let metronome = metronome_key.map(|k| Metronome::new(k).owned_by(OWNER).read_only());
    let metronome_view = sources::metronome_view(metronome.as_ref().map(|m| m as &dyn pricelab_core::connector::UsageBilling), &snap).await;
    t.status(&metronome_view.state, "Metronome", &metronome_view.detail);
    t.next(&metronome_view.next);
    // the cli writes the default workspace's database, so it reads that workspace's adapters
    let ws_sources = sources::workspace_sources(crate::api::DEFAULT_WS, &cfg);
    let (mut views, lines) = sources::collect_all(OWNER, &creds, &ws_sources, from, to).await;
    for v in &views {
        if v.state == "not_supported" {
            continue;
        }
        t.status(&v.state, &v.name, &v.detail);
        t.next(&v.next);
    }
    if lines.is_empty() {
        t.note("No AI cost was read. pricelab can still use cost events your app sends, or a cost per unit you set in the app.");
    }

    // 3. analyse and map
    t.step(3, "Match cost to Stripe customers");
    let mut mcfg: MappingCfg = existing.as_ref().map(|c| c.mapping.clone()).unwrap_or_default();
    let mut att = mapping::attribute_labelled(&lines, &mcfg, &snap, to, &sources::labels(&views));
    let mut suggestions = vec![];
    let open = att.unmatched.iter().filter(|u| u.kind.is_some_and(|k| k != sources::DimKind::User)).count();
    if open > 0 {
        match &cfg.llm_key {
            Some(key) if t.interactive || o.accept_suggestions => {
                let ask = format!(
                    "{open} keys or projects are not tied to a customer. Ask {} at {} to suggest matches? It gets their names and ids and your customer names and ids, nothing else.",
                    cfg.llm_model, cfg.llm_base_url
                );
                if t.ask(&ask, true) {
                    match mapping::suggest(OWNER, &cfg.llm_base_url, &cfg.llm_model, key, &att.unmatched, &snap.customers).await {
                        Ok(s) => suggestions = s,
                        Err(e) => t.note(&format!("No suggestions: {e:#}. The rules above still apply.")),
                    }
                }
            }
            Some(_) => t.note("A model could suggest matches for the rest. Run again without --yes, or with --accept-suggestions."),
            None => t.note("Set LLM_API_KEY to have a model suggest matches the rules cannot make."),
        }
    }
    let mut accepted = 0;
    for s in &suggestions {
        let q = format!(
            "{} {} \"{}\" belongs to {} ({})? {}",
            s.rule.provider.name(),
            s.rule.kind.label(),
            if s.rule.name.is_empty() { &s.rule.id } else { &s.rule.name },
            s.rule.customer_name,
            s.rule.customer,
            s.reason
        );
        let yes = if t.interactive { t.ask(&q, false) } else { o.accept_suggestions };
        if yes {
            mcfg.rules.retain(|r| !(r.provider == s.rule.provider && r.kind == s.rule.kind && r.id == s.rule.id));
            mcfg.rules.push(s.rule.clone());
            accepted += 1;
        }
    }
    if accepted > 0 {
        att = mapping::attribute_labelled(&lines, &mcfg, &snap, to, &sources::labels(&views));
    }
    let c = &att.coverage;
    println!("   {}", t.paint("1", &c.sentence()));
    if c.total_micros > 0 {
        for (how, m) in &att.by_how {
            let label = match how.as_str() {
                "tag" => "customer tag on each request",
                "own_resource" => "own key or project, named with the customer id",
                "metadata" => "named in Stripe customer metadata",
                "name" => "own key or project, named like the customer (check these)",
                "confirmed" => "confirmed by you",
                "allocated" => "shared, split by metered usage (estimate)",
                _ => "shared, nothing to split it by",
            };
            t.note(&format!("{:>10}  {:>5.1}%  {label}", usd(*m), c.pct(*m)));
        }
        t.note(&format!("{} customers carry AI cost in the last 30 days; {} matched by tag.", c.customers_with_cost, att.tag_customers));
    }
    for r in att.rules_used.iter().take(10) {
        t.note(&format!(
            "rule: {} {} \"{}\" -> {} ({}), {}",
            r.rule.provider.name(),
            r.rule.kind.label(),
            if r.rule.name.is_empty() { &r.rule.id } else { &r.rule.name },
            r.rule.customer_name,
            r.how_label.to_lowercase(),
            usd(r.cost_micros)
        ));
    }

    // 4. set up collection
    t.step(4, "Set up collection");
    let mut rules = mcfg.rules.clone();
    for r in &att.rules_used {
        if !rules.iter().any(|x| x.provider == r.rule.provider && x.kind == r.rule.kind && x.id == r.rule.id) {
            rules.push(r.rule.clone());
        }
    }
    // the pricing page: from the options, then the config file, then a question
    let mut pricing = existing.as_ref().and_then(|c| c.pricing.clone()).unwrap_or_default();
    if let Some(u) = &o.pricing_url {
        pricing.page_url = u.trim().to_string();
    }
    if !o.competitors.is_empty() {
        pricing.competitors = o.competitors.clone();
    }
    if pricing.page_url.is_empty() {
        if let Some(u) = t.line("Your public pricing page, to explain the pricing models against it") {
            pricing.page_url = u;
            while pricing.competitors.len() < 3 {
                match t.line("A competitor's pricing page") {
                    Some(c) => pricing.competitors.push(c),
                    None => break,
                }
            }
        }
    }
    for u in std::iter::once(&pricing.page_url).filter(|u| !u.is_empty()).chain(pricing.competitors.iter()) {
        if let Err(e) = crate::fetch::parse_url(u) {
            bail!("{u}: {e}");
        }
    }
    let file = FileConfig {
        version: 1,
        note: "Written by pricelab init. No keys in this file: each key is named by its environment variable. Rules tie a provider key, project or workspace to one Stripe customer; edit or remove any you do not agree with.".into(),
        stripe: StripeCfg { key_env: stripe_env.clone(), scope: cfg.scope.as_ref().map(|(k, v)| format!("{k}={v}")) },
        metronome: metronome.as_ref().map(|_| KeyRef { key_env: "METRONOME_API_KEY".into() }),
        sources: merge_sources(existing.as_ref(), &creds),
        mapping: MappingCfg { rules, allocate: mcfg.allocate.clone() },
        sync: SyncCfg { backfill_days: o.days, ..existing.as_ref().map(|c| c.sync.clone()).unwrap_or_default() },
        pricing: (!pricing.page_url.is_empty() || !pricing.competitors.is_empty()).then(|| pricing.clone()),
    };
    let json = serde_json::to_string_pretty(&file)?;
    let pasted: Vec<&Cred> = creds.iter().filter(|c| c.one_time).collect();
    let report_cfg = Some(json.clone());
    if o.dry_run {
        t.note(&format!("Dry run: would write {} ({} sources, {} rules) and store {} cost events.", o.config.display(), file.sources.len(), file.mapping.rules.len(), att.events.len()));
    } else {
        if t.ask(&format!("Write {} and store {} days of AI cost?", o.config.display(), o.days), true) {
            std::fs::write(&o.config, json + "\n").with_context(|| format!("could not write {}", o.config.display()))?;
            t.status("ok", "Config", &format!("{} ({} sources, {} rules, no keys)", o.config.display(), file.sources.len(), file.mapping.rules.len()));
            let mut policy = db.spend_policy()?;
            policy.collectors = sources::configured_collectors(Some(&file), &ws_sources);
            sources::update_spend_policy(&db, &policy)?;
            let att2 = sources::apply(&db, &mut snap, &lines, &views, &file.mapping, from, to, true)?;
            t.status("ok", "Backfill", &format!("{} cost events from {} days. A re-run replaces them, it never adds twice.", att2.events.len(), o.days));
            if db.app_cost_count()? > 0 {
                t.note("Your app also sends cost events. Where both exist for a customer and month, the app's events count.");
            }
        } else {
            t.note("Nothing written.");
        }
        t.status("ok", "Schedule", &format!("the server reads the providers again every {} hours (sync.every_hours)", file.sync.every_hours));
    }
    if !pasted.is_empty() {
        let names: Vec<&str> = pasted.iter().flat_map(|c| c.provider.key_envs().first().copied()).collect();
        t.next(&format!("You pasted keys this run. For the server to keep collecting, set {} in your .env.", names.join(", ")));
    }

    // 5. close the gap in the app's code
    t.step(5, "Tag AI calls with the Stripe customer id");
    let mut stacks: Vec<String> = vec![];
    if o.scan {
        let dir = std::env::current_dir()?;
        let found = code::scan(&dir, 5000);
        let untagged: Vec<&code::Finding> = found.iter().filter(|f| !f.tagged).collect();
        if found.is_empty() {
            t.note("No AI SDK calls found in this folder. Run pricelab init in your app's folder to have it checked.");
        } else {
            t.note(&format!("{} AI calls found, {} without a customer tag (read only, nothing was changed):", found.len(), untagged.len()));
            for f in untagged.iter().take(15) {
                t.note(&format!("  {}:{}  {}", f.file, f.line, f.text));
            }
            if untagged.len() > 15 {
                t.note(&format!("  and {} more", untagged.len() - 15));
            }
        }
        for f in &found {
            if !stacks.contains(&f.sdk) {
                stacks.push(f.sdk.clone());
            }
        }
    }
    for p in creds.iter().map(|c| c.provider) {
        let s = match p {
            Provider::VercelAiGateway => "vercel_ai_sdk",
            Provider::Openrouter => "openrouter",
            Provider::Litellm => "litellm",
            Provider::Anthropic => "anthropic",
            _ => "openai",
        };
        if !stacks.iter().any(|x| x == s) {
            stacks.push(s.into());
        }
    }
    if stacks.is_empty() {
        stacks.push("vercel_ai_sdk".into());
    }
    for s in code::snippets().into_iter().filter(|s| stacks.contains(&s.stack)).take(3) {
        println!("\n   {}", t.paint("1", &s.title));
        for l in s.code.lines() {
            println!("     {}", t.paint("36", l));
        }
        t.note(&s.note);
    }
    t.note("Every stack's snippet is on the Data sources screen.");

    // 6. the pricing page and competitors
    t.step(6, "Read your pricing page");
    if pricing.page_url.is_empty() && pricing.competitors.is_empty() {
        t.note("No pricing page given. Add one with --pricing-url, or on the Pricing screen. The models are then explained with your Stripe and cost data only.");
    } else {
        if cfg.llm_key.is_none() {
            t.note("No LLM_API_KEY: the plans are read with pricelab's plain parser. Check them on the Pricing screen.");
        }
        let mut ctx = crate::context::Context::default();
        let jobs: Vec<(String, String)> = std::iter::once(("page".to_string(), pricing.page_url.clone()))
            .filter(|(_, u)| !u.is_empty())
            .chain(pricing.competitors.iter().enumerate().map(|(i, u)| (format!("c{}", i + 1), u.clone())))
            .collect();
        for (id, url) in jobs {
            let started = std::time::Instant::now();
            let page = crate::fetch::fetch(&url).await;
            activity::record("default", "web", "GET", &url, "read a pricing page", if page.is_ok() { 200 } else { 0 }, started.elapsed().as_millis() as u64, None);
            let read = match page {
                Ok(p) => crate::context::extract("default", &cfg, &id, &p, &mut |_| {}).await,
                Err(e) => Err(e),
            };
            match read {
                Ok(info) => {
                    let unchecked = info.plans.iter().filter(|p| !p.verified).count();
                    let names: Vec<String> = info.plans.iter().map(|p| format!("{} {}", p.name, p.price.map(|x| crate::explain::money(x)).unwrap_or("custom".into()))).collect();
                    t.status("ok", if id == "page" { "Pricing page" } else { "Competitor" }, &format!("{}: {}", info.name, names.join(", ")));
                    if unchecked > 0 {
                        t.next(&format!("{unchecked} price(s) were not found in the page text. Check them on the Pricing screen."));
                    }
                    if id == "page" {
                        ctx.page = Some(info);
                    } else {
                        ctx.competitors.push(info);
                    }
                }
                Err(e) => t.status("error", if id == "page" { "Pricing page" } else { "Competitor" }, &redact(&format!("{url}: {e:#}"))),
            }
        }
        if !o.dry_run && !ctx.is_empty() {
            db.put("pricing_context", &ctx)?;
            t.note("Saved. The Pricing screen explains each model against it.");
        }
    }

    // 7. report
    let mut report = sources::make_report(false, stripe_view, metronome_view, std::mem::take(&mut views), &att, suggestions, from, to, file.sync.every_hours, report_cfg);
    report.note = format!("From pricelab init, {} days.", o.days);
    if !o.dry_run {
        db.put("sources_report", &report)?;
    }
    t.step(7, "Report");
    let connected: Vec<&str> = report.providers.iter().filter(|v| v.state == "connected").map(|v| v.name.as_str()).collect();
    t.note(&format!("Sources: Stripe, {}{}", if report.metronome.state == "connected" { "Metronome, " } else { "" }, if connected.is_empty() { "no AI provider yet".to_string() } else { connected.join(", ") }));
    t.note(&format!("Coverage: {}", report.coverage.sentence()));
    if !o.dry_run {
        let cost_sources = db.cost_sources(&db.spend_policy()?)?;
        for (source, feed) in cost_sources {
            let detail = match feed {
                crate::db::SpendFeed::Collector => "collector spend, including when coverage is partial. Switch to AUDR in workspace settings if needed.",
                crate::db::SpendFeed::Audr => "AUDR spend.",
            };
            t.note(&format!("{source} uses {detail}"));
        }
    }
    if report.coverage.allocated_micros + report.coverage.name_micros > 0 {
        t.note("Estimated: shared cost split by usage, and matches made on a name. The app labels both.");
    }
    for g in report.gaps.iter().take(4) {
        t.next(g);
    }
    let failed: Vec<&SourceView> = report.providers.iter().filter(|v| v.state == "denied" || v.state == "error").collect();
    for v in failed {
        t.next(&format!("{}: {}", v.name, v.next));
    }
    println!("\n   Open the app:  {}", t.paint("1", "npx github:wicolian/pricelab"));
    t.note("then Data sources, at http://localhost:8080/sources");
    Ok(())
}

fn merge_sources(existing: Option<&FileConfig>, creds: &[Cred]) -> Vec<SourceCfg> {
    let mut out: Vec<SourceCfg> = existing.map(|c| c.sources.clone()).unwrap_or_default();
    for c in creds {
        if out.iter().any(|s| s.provider == c.provider) {
            continue;
        }
        let key_env = if c.one_time { c.provider.key_envs().first().copied().unwrap_or("").to_string() } else { c.from.clone() };
        out.push(SourceCfg { provider: c.provider, key_env, base_url: c.base_url.clone().filter(|u| !has_userinfo(u)) });
    }
    out
}

/// the server's polling step: read the last week again from every configured
/// provider and replace those rows. providers revise recent days, so a week back
pub async fn poll_once(ws_id: &str, db: &Db, syncing: &tokio::sync::Mutex<()>, file: &FileConfig, extra: &pricelab_core::connector::CostSources) -> Result<String> {
    let creds: Vec<Cred> = file
        .sources
        .iter()
        .filter_map(|s| {
            sources::env_key(&[s.key_env.as_str()]).map(|(from, key)| Cred { provider: s.provider, key, from, one_time: false, base_url: s.base_url.clone() })
        })
        .collect();
    if creds.is_empty() && extra.is_empty() {
        return Ok("no provider keys set".into());
    }
    if db.get::<serde_json::Value>("snapshot")?.is_none() {
        return Ok("no margin check yet".into());
    }
    let to = chrono::Utc::now().timestamp();
    let from = sources::day_of(to - 7 * DAY);
    let (views, lines) = sources::collect_all(ws_id, &creds, extra, from, to).await;
    // the reads can take minutes: take the sync lock and the newest snapshot only now
    let _guard = syncing.lock().await;
    let Some(mut snap) = db.get::<sync::Snapshot>("snapshot")? else {
        return Ok("no margin check yet".into());
    };
    let att = sources::apply(db, &mut snap, &lines, &views, &file.mapping, from, to, true)?;
    if let Some(mut r) = db.get::<sources::Report>("sources_report")? {
        r.providers = views;
        r.generated_at = to;
        db.put("sources_report", &r)?;
    }
    Ok(format!("{} cost events from the last 7 days", att.events.len()))
}

/// the default workspace's sources live here while the server runs
pub type Workspaces = std::sync::Arc<std::sync::RwLock<std::collections::HashMap<String, std::sync::Arc<crate::api::Ws>>>>;

/// read provider cost again on the config file's schedule, for the default
/// workspace, when it has something to read: a source in the config file or one of
/// the workspace's own adapters. returns whether the schedule started.
pub fn start_collection(workspaces: Workspaces, file: FileConfig) -> bool {
    let adapters = workspaces.read().unwrap().get(crate::api::DEFAULT_WS).is_some_and(|ws| !ws.cost_sources.is_empty());
    if file.sync.every_hours == 0 || (file.sources.is_empty() && !adapters) {
        return false;
    }
    tokio::spawn(async move {
        loop {
            let ws = workspaces.read().unwrap().get(crate::api::DEFAULT_WS).cloned();
            if let Some(ws) = ws {
                match poll_once(&ws.id, &ws.db, &ws.syncing, &file, &ws.cost_sources).await {
                    Ok(s) => tracing::info!("provider cost: {s}"),
                    Err(e) => tracing::warn!("provider cost read failed: {e:#}"),
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(u64::from(file.sync.every_hours) * 3600)).await;
        }
    });
    true
}

#[cfg(test)]
mod collection_tests {
    use super::*;
    use crate::api::{Ws, DEFAULT_WS};
    use pricelab_core::connector::{BoxFuture, CostSource, CostSources};
    use std::sync::Arc;

    /// a workspace adapter that reads one line for one customer, no network
    struct Adapter(Provider);

    impl CostSource for Adapter {
        fn id(&self) -> &str {
            self.0.id()
        }

        fn collect(&self, from: i64, _to: i64) -> BoxFuture<'_, (SourceView, Vec<sources::CostLine>)> {
            let p = self.0;
            Box::pin(async move {
                let view = SourceView { id: p.id().into(), name: "Poll AI".into(), state: "connected".into(), ..Default::default() };
                let dim = sources::Dim { kind: sources::DimKind::User, id: "cus_P0000001".into(), name: String::new() };
                let line = sources::CostLine { provider: p, day: sources::day_of(from), cost_micros: 3_000, model: "poll-1".into(), tokens: 0, requests: 1, dims: vec![dim] };
                (view, vec![line])
            })
        }
    }

    #[tokio::test]
    async fn scheduled_collection_starts_and_reads_when_the_only_source_is_a_workspace_adapter() {
        let now = chrono::Utc::now().timestamp();
        let db = Db::open(":memory:").unwrap();
        let month = serde_json::json!({"billed_cents": 0, "paid_cents": 0, "failed": false, "invoices": [], "usage": {},
            "cost_micros": 0, "cost_by_feature": {}, "cost_by_model": {}, "tokens": 0});
        let customer = serde_json::json!({
            "id": "cus_P0000001", "name": "Northwind", "email": "", "country": "", "plan": "", "plan_name": "",
            "price_id": "", "seats": 1, "quantity": 1, "items": 1, "mrr_cents": 0, "currency": "usd",
            "subscription_id": null, "subscription_item_id": null, "sub_status": "active", "period_end": 0,
            "test_clock": null, "discount_coupon": null, "schedule_id": null, "months": [month]
        });
        let window = serde_json::json!({"start": now - 30 * DAY, "end": now + DAY, "label": "w"});
        db.put("snapshot", &serde_json::json!({
            "account_id": "acct", "account_name": "test", "as_of": now, "synced_at": now, "stripe_calls": 0, "took_ms": 0,
            "meters": [], "windows": [window], "customers": [customer]
        })).unwrap();
        let mut adapters = CostSources::default();
        adapters.register(Arc::new(Adapter(Provider::register("poll_ai").unwrap())));
        let cfg = Config::from_env().unwrap();
        let st = Stripe::new(String::new(), None).unwrap();
        let ws = Ws {
            id: DEFAULT_WS.into(),
            billing: Arc::new(sync::stripe_billing(&st.clone().read_only(), &cfg)),
            cfg,
            st,
            db: db.clone(),
            metronome: None,
            usage: None,
            cost_sources: adapters,
            replay: Default::default(),
            switch: Default::default(),
            crash: Default::default(),
            syncing: Default::default(),
            seeding: Default::default(),
            account: serde_json::Value::Null,
            visitor: false,
            last_seen: Default::default(),
            warm: Default::default(),
            warm_error: Default::default(),
            link: None,
        };
        let workspaces: Workspaces = Arc::new(std::sync::RwLock::new(std::collections::HashMap::from([(DEFAULT_WS.to_string(), Arc::new(ws))])));
        // a schedule and no provider source in the config file
        let file = FileConfig {
            version: 1,
            note: String::new(),
            stripe: StripeCfg { key_env: "STRIPE_SECRET_KEY".into(), scope: None },
            metronome: None,
            sources: vec![],
            mapping: MappingCfg::default(),
            sync: SyncCfg { every_hours: 6, backfill_days: 90 },
            pricing: None,
        };

        assert!(start_collection(workspaces, file), "scheduled collection did not start");
        let mut stored = vec![];
        for _ in 0..100 {
            stored = db.costs_raw(0).unwrap().into_iter().filter(|e| e.id.starts_with("src:poll_ai:")).map(|e| (e.customer, e.cost_micros)).collect();
            if !stored.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(stored, vec![("cus_P0000001".to_string(), 3_000)]);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn errors_never_show_a_key() {
        let e = "stripe 403: The provided key 'rkcs_test_51AbCdEf*****onbJ' does not have access. Bearer sk-proj-abcdefghijklmnop.";
        let r = super::redact(e);
        assert!(!r.contains("rkcs_test") && !r.contains("sk-proj"), "{r}");
        assert!(r.contains("does not have access"));
        // built at run time so the leak scanner does not read the made-up keys as real ones
        let fake = |p: &str| format!("{p}{}", "0123456789abcdef");
        let r = super::redact(&format!("key={}\nAuthorization: Bearer {}", fake("sk-or-v1-"), fake("vck_")));
        assert!(!r.contains("sk-or") && !r.contains("vck_"), "{r}");
    }
}
