// SPDX-License-Identifier: Apache-2.0
//! finance notes: what pricing has to respect from a business's own deals.
//! promised discounts, custom deals, plan exceptions, renewal dates and cost
//! notes, each tied to a customer. the server reads them from slack.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Note {
    pub id: String,
    /// price_lock, custom_deal, discount, exception, renewal, cost
    pub kind: String,
    pub customer_id: Option<String>,
    pub customer: String,
    pub summary: String,
    /// yyyy-mm-dd, when the note stops applying
    pub until: Option<String>,
    pub channel: String,
    pub link: Option<String>,
    #[serde(default)]
    pub fictional: bool,
    #[serde(default)]
    pub edited: bool,
}

impl Note {
    /// a note that keeps a customer where they are: a price lock or a custom deal that has not ended
    pub fn holds(&self, today: &str) -> bool {
        matches!(self.kind.as_str(), "price_lock" | "custom_deal") && self.until.as_deref().map(|u| u >= today).unwrap_or(true)
    }
}

/// customers the switch must leave alone today, with the note that says why
pub fn holds<'a>(notes: &'a [Note], today: &str) -> Vec<(&'a str, &'a Note)> {
    notes.iter().filter(|n| n.holds(today)).filter_map(|n| n.customer_id.as_deref().map(|c| (c, n))).collect()
}
