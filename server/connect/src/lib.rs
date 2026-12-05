//! pricelab-connect: the connectors. each one talks to one outside system and
//! hands pricelab-core plain types through a core trait:
//!
//! | module | system | trait |
//! |---|---|---|
//! | [`billing`] | stripe customers, subscriptions, invoices, meters | [`pricelab_core::connector::BillingSource`] |
//! | [`providers`] | openai, anthropic, openrouter, vercel ai gateway, litellm cost apis | [`pricelab_core::connector::CostSource`] |
//! | [`stripe`] | the raw stripe client (also used for invoice preview, schedules, credit grants) | |
//! | [`metronome`] | metronome customers and billable metrics (and the raw client) | [`pricelab_core::connector::UsageBilling`] |
//! | [`fetch`] | public web pages, with private and internal addresses refused | |
//!
//! every outside call lands in [`activity`], so a person can see what was read and why.

pub mod activity;
pub mod billing;
pub mod fetch;
pub mod licence;
pub mod metronome;
pub mod providers;
pub mod secret;
pub mod stripe;
