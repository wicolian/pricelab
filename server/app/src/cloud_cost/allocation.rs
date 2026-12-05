#![forbid(unsafe_code)]

use super::{Export, valid_text};
use chrono::NaiveDate;
use pricelab_core::snapshot::Snapshot;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use utoipa::ToSchema;

const MAX_RULES: usize = 16;
const MAX_MAPPINGS: usize = 1_000;
const MAX_EVIDENCE: usize = 100_000;

#[derive(Clone, Debug, Default, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CloudAllocationRules {
    /// First matching rule with a valid customer or positive usage wins.
    #[schema(max_items = 16)]
    pub rules: Vec<CloudAllocationRule>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum CloudAllocationRule {
    Tag {
        id: String,
        tag: String,
        mapping: BTreeMap<String, String>,
    },
    UsageShare {
        id: String,
        meter: String,
        /// Omit to explicitly apply this rule to any row not allocated by earlier rules.
        match_tag: Option<TagMatch>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TagMatch {
    pub key: String,
    pub value: String,
}

impl TagMatch {
    fn matches(&self, tags: &BTreeMap<String, String>) -> bool {
        tags.get(&self.key) == Some(&self.value)
    }
}

impl CloudAllocationRules {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.rules.len() > MAX_RULES {
            return Err("At most 16 ordered allocation rules are supported");
        }
        let mut ids = BTreeSet::new();
        for rule in &self.rules {
            let id = match rule {
                CloudAllocationRule::Tag { id, tag, mapping } => {
                    if !valid_text(tag)
                        || mapping.is_empty()
                        || mapping.len() > MAX_MAPPINGS
                        || !mapping
                            .iter()
                            .all(|(value, customer)| valid_text(value) && valid_text(customer))
                    {
                        return Err(
                            "Tag rules need a tag and 1 to 1000 nonempty tag-to-customer mappings",
                        );
                    }
                    id
                }
                CloudAllocationRule::UsageShare {
                    id,
                    meter,
                    match_tag,
                } => {
                    if !valid_text(meter)
                        || match_tag
                            .as_ref()
                            .is_some_and(|tag| !valid_text(&tag.key) || !valid_text(&tag.value))
                    {
                        return Err(
                            "Usage share rules need a meter and a nonempty tag key and value when filtered",
                        );
                    }
                    id
                }
            };
            if !super::valid_slug(id) || !ids.insert(id) {
                return Err(
                    "Rule ids must be unique slugs of 1 to 64 lowercase letters, digits, hyphens or underscores",
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct CloudAllocationEvidence {
    pub source: String,
    pub file_sha256: String,
    /// Physical CSV line where the record starts, with the header on line 1.
    pub row: u32,
    #[schema(value_type = String, format = Date)]
    pub day: NaiveDate,
    pub amount_cents: i64,
    pub rule: AppliedCloudRule,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum AppliedCloudRule {
    Tag {
        id: String,
        priority: usize,
        tag: String,
        value: String,
    },
    UsageShare {
        id: String,
        priority: usize,
        meter: String,
        match_tag: Option<TagMatch>,
        /// UTC epoch seconds, inclusive.
        window_start: i64,
        /// UTC epoch seconds, exclusive.
        window_end: i64,
        customer_millionths: i64,
        /// Decimal string to preserve precision in API clients.
        total_millionths: String,
    },
    Unallocated,
}

impl AppliedCloudRule {
    pub fn label(&self) -> String {
        match self {
            Self::Tag { id, .. } => format!("Allocation rule {id} (tag)"),
            Self::UsageShare { id, .. } => format!("Allocation rule {id} (usage share)"),
            Self::Unallocated => "Unallocated".into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AllocationError {
    #[error(
        "The allocation would produce more than 100000 evidence entries. Narrow the usage share rule or upload fewer rows"
    )]
    TooManyEntries,
}

pub struct Allocation<'a> {
    pub customer: Option<&'a str>,
    pub evidence: CloudAllocationEvidence,
}

type UsageWeights<'a> = Vec<(&'a str, i64)>;
type UsageByWindow<'a> = BTreeMap<(usize, &'a str), UsageWeights<'a>>;

fn weights<'a>(snap: &'a Snapshot, rules: &'a CloudAllocationRules) -> UsageByWindow<'a> {
    let wanted: BTreeSet<&str> = rules
        .rules
        .iter()
        .filter_map(|r| match r {
            CloudAllocationRule::UsageShare { meter, .. }
                if snap.meters.iter().any(|m| &m.event_name == meter) =>
            {
                Some(meter.as_str())
            }
            _ => None,
        })
        .collect();
    let mut result: UsageByWindow<'a> = BTreeMap::new();
    for customer in &snap.customers {
        for (index, month) in customer.months.iter().enumerate() {
            for &meter in &wanted {
                if let Some(weight) = month
                    .usage
                    .get(meter)
                    .and_then(|units| usage_weight(*units))
                {
                    result
                        .entry((index, meter))
                        .or_default()
                        .push((&customer.id, weight));
                }
            }
        }
    }
    result
}

// The billing snapshot publishes quantities as f64. Quantise to millionths once
// before distributing integer cents. Ignore absent or unrepresentable readings.
#[allow(clippy::cast_possible_truncation)]
fn usage_weight(units: f64) -> Option<i64> {
    let scaled = (units * 1_000_000.0).round();
    (1.0..=1.0e18).contains(&scaled).then_some(scaled as i64)
}

fn split(cents: i64, weights: &[(&str, i64)]) -> Vec<i64> {
    let total: i128 = weights.iter().map(|(_, weight)| i128::from(*weight)).sum();
    if total == 0 {
        return Vec::new();
    }
    let sign = cents.signum();
    let cents = cents.unsigned_abs();
    let mut shares: Vec<_> = weights
        .iter()
        .enumerate()
        .map(|(index, (customer, weight))| {
            let share = i128::from(cents) * i128::from(*weight);
            (index, *customer, share / total, share % total)
        })
        .collect();
    let spare = i128::from(cents) - shares.iter().map(|s| s.2).sum::<i128>();
    shares.sort_unstable_by(|a, b| b.3.cmp(&a.3).then_with(|| a.1.cmp(b.1)));
    for (i, share) in shares.iter_mut().enumerate() {
        if i as i128 >= spare {
            break;
        }
        share.2 += 1;
    }
    shares.sort_unstable_by_key(|s| s.0);
    shares
        .into_iter()
        .map(|s| i64::try_from(s.2 * i128::from(sign)).unwrap_or_default())
        .collect()
}

struct Allocator<'a> {
    snapshot: Option<&'a Snapshot>,
    rules: &'a CloudAllocationRules,
    customers: BTreeMap<&'a str, &'a str>,
    weights: UsageByWindow<'a>,
    entries: Vec<Allocation<'a>>,
}

impl<'a> Allocator<'a> {
    fn post(
        &mut self,
        file: &Export,
        row: &super::Row,
        customer: Option<&'a str>,
        cents: i64,
        rule: AppliedCloudRule,
    ) -> Result<(), AllocationError> {
        if self.entries.len() >= MAX_EVIDENCE {
            return Err(AllocationError::TooManyEntries);
        }
        self.entries.push(Allocation {
            customer,
            evidence: CloudAllocationEvidence {
                source: file.receipt.source.clone(),
                file_sha256: file.receipt.file_sha256.clone(),
                row: row.number,
                day: row.day,
                amount_cents: cents,
                rule,
            },
        });
        Ok(())
    }

    fn row(&mut self, file: &Export, row: &super::Row) -> Result<(), AllocationError> {
        for (index, rule) in self.rules.rules.iter().enumerate() {
            let priority = index + 1;
            match rule {
                CloudAllocationRule::Tag { id, tag, mapping } => {
                    let Some(value) = row.tags.get(tag) else {
                        continue;
                    };
                    let Some(customer) = mapping
                        .get(value)
                        .and_then(|id| self.customers.get(id.as_str()))
                    else {
                        continue;
                    };
                    return self.post(
                        file,
                        row,
                        Some(customer),
                        row.cents,
                        AppliedCloudRule::Tag {
                            id: id.clone(),
                            priority,
                            tag: tag.clone(),
                            value: value.clone(),
                        },
                    );
                }
                CloudAllocationRule::UsageShare {
                    id,
                    meter,
                    match_tag,
                } => {
                    if match_tag
                        .as_ref()
                        .is_some_and(|tag| !tag.matches(&row.tags))
                    {
                        continue;
                    }
                    let day = super::day_start(row.day);
                    let Some((window_index, window)) = self.snapshot.and_then(|snap| {
                        snap.windows
                            .iter()
                            .enumerate()
                            .find(|(_, w)| w.start <= day && day < w.end)
                    }) else {
                        continue;
                    };
                    let Some(weights) = self.weights.get(&(window_index, meter.as_str())) else {
                        continue;
                    };
                    let total: i128 = weights.iter().map(|(_, weight)| i128::from(*weight)).sum();
                    if self.entries.len().saturating_add(weights.len()) > MAX_EVIDENCE {
                        return Err(AllocationError::TooManyEntries);
                    }
                    let weights = weights.clone();
                    for ((customer, weight), cents) in
                        weights.iter().zip(split(row.cents, &weights))
                    {
                        if cents != 0 {
                            self.post(
                                file,
                                row,
                                Some(customer),
                                cents,
                                AppliedCloudRule::UsageShare {
                                    id: id.clone(),
                                    priority,
                                    meter: meter.clone(),
                                    match_tag: match_tag.clone(),
                                    window_start: window.start,
                                    window_end: window.end,
                                    customer_millionths: *weight,
                                    total_millionths: total.to_string(),
                                },
                            )?;
                        }
                    }
                    return Ok(());
                }
            }
        }
        self.post(file, row, None, row.cents, AppliedCloudRule::Unallocated)
    }
}

pub fn allocate<'a>(
    files: impl IntoIterator<Item = &'a Export>,
    rules: &'a CloudAllocationRules,
    snapshot: Option<&'a Snapshot>,
) -> Result<Vec<Allocation<'a>>, AllocationError> {
    let mut allocator = Allocator {
        snapshot,
        rules,
        customers: snapshot
            .into_iter()
            .flat_map(|s| s.customers.iter())
            .map(|c| (c.id.as_str(), c.id.as_str()))
            .collect(),
        weights: snapshot.map_or_else(BTreeMap::new, |s| weights(s, rules)),
        entries: Vec::new(),
    };
    for file in files {
        for row in &file.rows {
            allocator.row(file, row)?;
        }
    }
    Ok(allocator.entries)
}
