//! L12: a cheaper model for losing customers. the saving comes only from the workspace's own
//! per operation records: what one run of a feature costs on each model the workspace already
//! uses for it. no token price table. only customers below the target margin (an L1 finding) count,
//! month by month.

use super::{finding_id, money, micros_to_cents, Action, Basis, Finding, Lever, LeverError, RunRow, Settings, Status};
use crate::engine::{money::fmt_rate, Rate};
use crate::snapshot::Snapshot;
use serde_json::json;
use std::collections::BTreeMap;

pub struct Out {
    pub findings: Vec<Finding>,
    pub status: Status,
}

#[derive(Default, Clone, Copy)]
struct Tally {
    runs: i64,
    cost: i64,
}

/// micro dollars per run, as a rate for words
fn per_run(t: Tally) -> String {
    if t.runs == 0 {
        return "$0".into();
    }
    let millionths_of_cent = i128::from(t.cost) * 100 / i128::from(t.runs);
    fmt_rate(Rate(i64::try_from(millionths_of_cent).unwrap_or(i64::MAX)))
}

/// # Errors
/// amounts that overflow
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
pub fn detect(snap: &Snapshot, runs: &[RunRow], margin: &[Finding], s: &Settings) -> Result<Out, LeverError> {
    let lever = Lever::ModelSavings;
    if runs.is_empty() {
        return Ok(Out {
            findings: vec![],
            status: Status::no_data(
                lever,
                "No per operation records (AUDR) yet, so the cost of one run on each model is unknown",
                "Send one AUDR record per AI operation with the SDK, with the feature and model set",
            ),
        });
    }
    let (start, end) = (snap.windows.first().map_or(0, |w| w.start), snap.windows.last().map_or(0, |w| w.end));
    // the workspace's cost per run, per feature and model
    let mut ws: BTreeMap<(&str, &str), Tally> = BTreeMap::new();
    for r in runs.iter().filter(|r| r.day >= start && r.day < end && r.runs > 0) {
        let t = ws.entry((r.feature.as_str(), r.model.as_str())).or_default();
        t.runs = t.runs.checked_add(r.runs).ok_or(LeverError::Overflow)?;
        t.cost = t.cost.checked_add(r.cost_micros).ok_or(LeverError::Overflow)?;
    }
    // per feature: the trusted models and the cheapest one
    let mut cheapest: BTreeMap<&str, (&str, Tally)> = BTreeMap::new();
    let mut trusted_models: BTreeMap<&str, usize> = BTreeMap::new();
    for ((feature, model), t) in &ws {
        if t.runs < s.min_runs {
            continue;
        }
        *trusted_models.entry(feature).or_default() += 1;
        let better = match cheapest.get(feature) {
            // a lower cost per run: cost_a / runs_a < cost_b / runs_b
            Some((_, c)) => i128::from(t.cost) * i128::from(c.runs) < i128::from(c.cost) * i128::from(t.runs),
            None => true,
        };
        if better {
            cheapest.insert(feature, (model, *t));
        }
    }
    let two_models = trusted_models.values().any(|n| *n >= 2);
    if !two_models {
        return Ok(Out {
            findings: vec![],
            status: Status::no_data(
                lever,
                format!("No feature in your records runs on two models with at least {} runs each, so there is nothing to compare", s.min_runs),
                "Send AUDR records for a feature that runs on more than one model, or try a second model on a share of the runs",
            ),
        });
    }
    let mut findings = vec![];
    for (f, (wi, w)) in margin.iter().flat_map(|f| snap.windows.iter().enumerate().map(move |x| (f, x))) {
        let mut mine: BTreeMap<(&str, &str), i64> = BTreeMap::new();
        for r in runs.iter().filter(|r| r.customer == f.customer && r.day >= w.start && r.day < w.end) {
            *mine.entry((r.feature.as_str(), r.model.as_str())).or_default() += r.runs;
        }
        let mut by_feature: BTreeMap<&str, (i128, Vec<serde_json::Value>, i64)> = BTreeMap::new();
        for ((feature, model), n) in &mine {
            let Some((cheap, c)) = cheapest.get(feature) else { continue };
            let Some(t) = ws.get(&(*feature, *model)) else { continue };
            if model == cheap || t.runs < s.min_runs || *n <= 0 {
                continue;
            }
            // runs x (cost per run on this model - cost per run on the cheaper one), exact
            let num = i128::from(*n) * (i128::from(t.cost) * i128::from(c.runs) - i128::from(c.cost) * i128::from(t.runs));
            let den = i128::from(t.runs) * i128::from(c.runs);
            if num <= 0 || den <= 0 {
                continue;
            }
            let e = by_feature.entry(feature).or_insert((0, vec![], 0));
            e.0 += super::div_half_up(num, den);
            e.2 += *n;
            e.1.push(json!({"from": model, "to": cheap, "runs": n, "from_per_run": per_run(*t), "to_per_run": per_run(*c), "from_sample": t.runs, "to_sample": c.runs}));
        }
        for (feature, (micros, moves, n)) in by_feature {
            let cents = micros_to_cents(micros)?;
            if cents <= 0 {
                continue;
            }
            let Some((cheap, c)) = cheapest.get(feature) else { continue };
            let from: Vec<String> = moves.iter().filter_map(|m| m["from"].as_str().map(String::from)).collect();
            let words = format!(
                "Moving the {n} {feature} runs of {} in {} from {} to {cheap} ({} a run, a model you already use for {feature}) would have saved about {}. Estimated from your own records ({} runs on {cheap}); check quality before switching.",
                f.customer_name,
                w.label,
                from.join(" and "),
                per_run(*c),
                money(cents),
                c.runs
            );
            findings.push(Finding {
                id: finding_id(lever, &f.customer, &snap.windows, wi, feature),
                lever,
                customer: f.customer.clone(),
                customer_name: f.customer_name.clone(),
                month: wi,
                month_label: w.label.clone(),
                found_cents: cents,
                basis: Basis::Estimate,
                explanation: words,
                action: Action {
                    kind: "harness_downgrade".into(),
                    steps: format!("Add a harness downgrade rule for this customer's {feature} runs to {cheap}, in log mode for 14 days with the quality guard, then on with an approval."),
                    route: "POST /api/harness/rule".into(),
                    needs_approval: true,
                },
                numbers: json!({"feature": feature, "to_model": cheap, "runs": n, "moves": moves, "saving_cents": cents}),
            });
        }
    }
    let clean = if margin.is_empty() { "No customer is below target, so no model change is needed" } else { "Losing customers already run on the cheapest model you use for each feature" };
    let status = Status::looked(lever, &findings, clean, vec![]);
    Ok(Out { findings, status })
}
