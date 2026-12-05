//! pricelab-core: the math behind pricelab, with no io. no network, no
//! database, no async runtime, no clock reads: plain serde types in, plain
//! results out, so it runs the same in a server, a cli, a test or a notebook.
//!
//! the flow, in the order pricelab runs it:
//!
//! 1. a [`snapshot::Snapshot`] of a billing account (from any [`connector::BillingSource`])
//! 2. ai cost put on each customer month: [`cost::attach`] (rows from any [`connector::CostStore`],
//!    lines from any [`connector::CostSource`] matched to customers by [`sources::mapping::attribute`],
//!    or [`audr`] records)
//! 3. who costs more than they pay: [`margin::analyse`]
//! 4. three pricing models drafted from it: [`pricing::draft`], explained by [`explain`]
//! 5. the replayed bills summed per model: [`replay`]
//! 6. the rules a switch can not break: [`guard`]; the pre-call check: [`harness`]
//! 7. the words all of it agrees on: [`ontology`]
//! 8. every dollar lost on pricing, per customer month, and one money found number: [`levers`]
//!
//! all pricing math (units, price shapes, contracts, tenants, invoices to the cent) lives in
//! the [`engine`] crate, pricelab-pricing. [`contracts`] prices a contract's margin and what-if
//! with it, and [`replay`] uses it for the shapes Stripe has no native object for.
//!
//! who owns what, and what an api key may do: [`tenancy`]

pub use pricelab_pricing as engine;

pub mod audr;
pub mod connector;
pub mod context;
pub mod contracts;
pub mod cost;
pub mod explain;
pub mod finance;
pub mod finding;
pub mod guard;
pub mod harness;
pub mod html;
pub mod levers;
pub mod local;
pub mod margin;
pub mod ontology;
pub mod pricing;
pub mod replay;
pub mod rng;
pub mod snapshot;
pub mod sources;
pub mod tenancy;
