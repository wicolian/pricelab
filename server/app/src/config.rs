use anyhow::Result;

#[derive(Clone, Debug)]
pub struct Config {
    /// optional: without it the server starts empty and people connect from the ui
    pub stripe_key: Option<String>,
    pub stripe_account: Option<String>,
    /// optional "key=value": only read customers with this metadata, and meters
    /// whose event_name starts with "<value>_". use it when the stripe account
    /// holds more than the business you want to look at.
    pub scope: Option<(String, String)>,
    pub llm_key: Option<String>,
    pub llm_base_url: String,
    pub llm_model: String,
    pub metronome_key: Option<String>,
    pub db_path: String,
    pub port: u16,
    pub public_url: String,
    pub web_dir: String,
    pub webhook_secret: Option<String>,
    pub self_billing: bool,
    /// let workspaces without their own llm key use the server's
    pub shared_llm: bool,
    /// a public demo: the server's own workspace is look-only, visitors run things on their own keys
    pub default_readonly: bool,
    /// signed in with Stripe: "reader" (read permissions) or "switch" (can also write)
    pub oauth_app: Option<String>,
    /// a live Stripe account and the licence that covers it. never set from env
    pub live_account: Option<String>,
    pub licence: Option<crate::licence::Licence>,
    /// the money levers (`GET /api/levers`): off unless PRICELAB_MONEY_LEVERS=on, so the demo
    /// and self hosted servers see no change. the platform layer's flags take this over
    pub money_levers: bool,
    /// Stripe `sum` meters whose event value is a count of operations (one event per batch of
    /// runs, say), from `PRICELAB_COUNT_METERS` (event names, comma separated). only these sum
    /// meters are compared with per operation records; any other sum meter adds tokens, minutes
    /// or credits and is a different unit
    pub count_meters: Vec<String>,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let stripe_key = env("STRIPE_SECRET_KEY");
        let scope = env("PRICELAB_SCOPE").and_then(|s| {
            let (k, v) = s.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        });
        let llm_key = env("LLM_API_KEY").or_else(|| env("OPENAI_API_KEY"));
        Ok(Self {
            stripe_key,
            stripe_account: env("STRIPE_ACCOUNT"),
            scope,
            llm_key,
            llm_base_url: env("LLM_BASE_URL").unwrap_or_else(|| "https://api.openai.com/v1".into()),
            llm_model: env("LLM_MODEL").unwrap_or_else(|| "gpt-6-luna".into()),
            metronome_key: env("METRONOME_API_KEY"),
            db_path: env("PRICELAB_DB").unwrap_or_else(|| "data/pricelab.db".into()),
            port: env("PORT").and_then(|p| p.parse().ok()).unwrap_or(8080),
            public_url: env("PUBLIC_URL").unwrap_or_else(|| "http://localhost:8080".into()),
            web_dir: env("PRICELAB_WEB_DIR").unwrap_or_else(|| "../web/dist".into()),
            webhook_secret: env("STRIPE_WEBHOOK_SECRET"),
            self_billing: env("PRICELAB_SELF_BILLING").map(|v| v != "off").unwrap_or(true),
            shared_llm: env("PRICELAB_SHARED_LLM").map(|v| v == "on").unwrap_or(false),
            default_readonly: env("PRICELAB_DEFAULT_READONLY").map(|v| v == "on").unwrap_or(false),
            oauth_app: None,
            live_account: None,
            licence: None,
            money_levers: env("PRICELAB_MONEY_LEVERS").map(|v| v == "on").unwrap_or(false),
            count_meters: env("PRICELAB_COUNT_METERS").map(|v| v.split(',').map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).collect()).unwrap_or_default(),
        })
    }

    /// the part of the billing account this workspace looks at
    pub fn scope(&self) -> pricelab_core::snapshot::Scope {
        pricelab_core::snapshot::Scope(self.scope.clone())
    }

    /// meter event names that belong to the business being analysed
    pub fn meter_in_scope(&self, event_name: &str) -> bool {
        self.scope().meter_in_scope(event_name)
    }

    /// products that belong to the business being analysed (pricelab's own billing products never do)
    pub fn product_in_scope(&self, p: &serde_json::Value) -> bool {
        self.scope().product_in_scope(p)
    }

    /// metadata every object pricelab creates for the business carries
    pub fn scope_meta(&self) -> Vec<(String, String)> {
        let mut m = vec![("created_by".to_string(), "pricelab".to_string())];
        if let Some((k, v)) = &self.scope {
            m.push((k.clone(), v.clone()));
        }
        m
    }

    /// prefix for new meter event names the switch creates
    pub fn meter_prefix(&self) -> String {
        match &self.scope {
            Some((_, v)) => format!("{v}_"),
            None => "pl_".into(),
        }
    }
}
