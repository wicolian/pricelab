// SPDX-License-Identifier: Apache-2.0
//! the seams a connector plugs into. pricelab-core never calls a network or a
//! database itself: a billing system, an ai cost source or a cost store is
//! anything that implements one of these traits. pricelab-connect ships the
//! stripe, metronome and ai provider ones; a new source is a new impl, not an
//! edit to the server.

use crate::snapshot::Snapshot;
use crate::sources::{CostLine, SourceView};
use std::future::Future;
use std::pin::Pin;

pub use crate::cost::CostStore;

/// a boxed future, so the traits stay usable as `dyn` objects without an async runtime in core
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// a billing system pricelab reads customers, plans, invoices and usage from.
/// it returns a snapshot with every month's ai cost at zero; the cost is put on
/// afterwards from a [`CostStore`] with [`crate::cost::attach`].
pub trait BillingSource: Send + Sync {
    /// short lowercase id, for example "stripe"
    fn id(&self) -> &str;
    fn read(&self) -> BoxFuture<'_, anyhow::Result<Snapshot>>;
}

/// a place ai cost comes from: a model provider's cost api, a gateway, a log.
/// it returns how the connection looks (connected, denied, not set) and the
/// cost lines it found for [from, to). it never fails: a failure is a view
/// with state "error" or "denied" and no lines.
pub trait CostSource: Send + Sync {
    /// short lowercase id, for example "openai"
    fn id(&self) -> &str;
    fn collect(&self, from: i64, to: i64) -> BoxFuture<'_, (SourceView, Vec<CostLine>)>;
}

/// a source that can not be read (no key, or a provider pricelab does not
/// support yet): it only reports why, so the report still lists it
#[derive(Clone, Debug)]
pub struct Unavailable(pub SourceView);

impl CostSource for Unavailable {
    fn id(&self) -> &str {
        &self.0.id
    }

    fn collect(&self, _from: i64, _to: i64) -> BoxFuture<'_, (SourceView, Vec<CostLine>)> {
        let view = self.0.clone();
        Box::pin(async move { (view, vec![]) })
    }
}

/// the cost sources one workspace reads besides the built-in providers. each
/// workspace builds its own from its own config and keys when it is created, so a
/// workspace only ever reads its own sources: there is no list shared by the server.
#[derive(Clone, Default)]
pub struct CostSources(Vec<std::sync::Arc<dyn CostSource>>);

impl CostSources {
    /// add a source. give its lines a [`crate::sources::Provider`] from
    /// [`crate::sources::Provider::register`]. sources are read in the order added.
    pub fn register(&mut self, source: std::sync::Arc<dyn CostSource>) {
        self.0.push(source);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &std::sync::Arc<dyn CostSource>> {
        self.0.iter()
    }

    /// the ids of these sources: the workspace's configured collectors besides the built-in ones
    #[must_use]
    pub fn ids(&self) -> std::collections::BTreeSet<String> {
        self.0.iter().map(|s| s.id().to_string()).collect()
    }
}

impl std::fmt::Debug for CostSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.iter().map(CostSource::id)).finish()
    }
}

impl CostSource for std::sync::Arc<dyn CostSource> {
    fn id(&self) -> &str {
        self.as_ref().id()
    }

    fn collect(&self, from: i64, to: i64) -> BoxFuture<'_, (SourceView, Vec<CostLine>)> {
        self.as_ref().collect(from, to)
    }
}

/// one customer in a usage billing system, by every id it answers to
/// (its external id and its ingest aliases)
#[derive(Clone, Debug, Default)]
pub struct UsageCustomer {
    pub ids: Vec<String>,
}

/// what a usage billing system holds, read once for the data sources report
#[derive(Clone, Debug, Default)]
pub struct UsageAccount {
    /// the first page of customers
    pub customers: Vec<UsageCustomer>,
    /// true when there are more customers than the first page
    pub more: bool,
    /// how many billable metrics it has
    pub metrics: usize,
}

/// a usage billing system pricelab reads next to the main billing account, for
/// example metronome. read only.
pub trait UsageBilling: Send + Sync {
    /// short lowercase id, for example "metronome"
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn read(&self) -> BoxFuture<'_, anyhow::Result<UsageAccount>>;
}
