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
