//! A small, deterministic forecast for an equally spaced series of monthly observations.

use super::{Confidence, Range};

/// Six observations have distances 1..=5. This common denominator represents all
/// pairwise slopes and their median without floating-point arithmetic.
const SCALE: i128 = 120;
pub(super) const MAX_MONTHS: usize = 6;

pub(super) struct Fit {
    pub range: Range,
    pub slope: i128,
    pub months: usize,
    pub confidence: Confidence,
}

impl Fit {
    pub fn trend_words(&self, last: i64) -> String {
        if self.slope == 0 {
            return "steady".into();
        }
        if last == 0 {
            let units = crate::money::div_round(self.slope, SCALE, crate::Rounding::HalfUp);
            return format!("{units:+} per month from zero");
        }
        let pct = crate::money::div_round(
            self.slope * 100,
            SCALE * i128::from(last),
            crate::Rounding::HalfUp,
        );
        format!("{pct:+}% per month")
    }
}

fn median(mut values: Vec<i128>) -> i128 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    i128::midpoint(values[values.len() / 2], values[(values.len() - 1) / 2])
}

fn quantity(scaled: i128) -> i64 {
    let units = crate::money::div_round(scaled, SCALE, crate::Rounding::HalfUp);
    i64::try_from(units.max(0)).unwrap_or(i64::MAX)
}

/// Theil-Sen takes the median of pairwise slopes, limiting the effect of extreme
/// slopes. See Sen (1968), doi:10.1080/01621459.1968.10480934.
/// With 1-2 samples hold the latest level and use a band at least 50% wide on either
/// side. With 3-6 samples use the empirical 10th/90th residual quantiles
/// (nearest rank, so the most extreme residuals at this sample size).
pub(super) fn fit(values: &[Option<i64>], months_ahead: i64, sparse_floor: i64) -> Option<Fit> {
    let start = values.len().saturating_sub(MAX_MONTHS);
    let points: Vec<_> = (0_i128..)
        .zip(&values[start..])
        .filter_map(|(x, y)| Some((x, i128::from((*y)?) * SCALE)))
        .collect();
    let &(_, latest) = points.last()?;
    let months = points.len();
    let (slope, mid, lo, hi) = if months < 3 {
        let band = (latest / 2).max(SCALE * i128::from(sparse_floor));
        let oldest = points.first().map_or(latest, |(_, y)| *y);
        (
            0,
            latest,
            (oldest - latest).min(-band),
            (oldest - latest).max(band),
        )
    } else {
        let slopes = points.iter().enumerate().flat_map(|(i, &(x, y))| {
            points[i + 1..]
                .iter()
                .map(move |&(right, value)| (value - y) / (right - x))
        });
        let slope = median(slopes.collect());
        let intercept = median(points.iter().map(|&(x, y)| y - slope * x).collect());
        let residuals = points.iter().map(|&(x, y)| y - (intercept + slope * x));
        let lo = residuals.clone().min().unwrap_or(0).min(0);
        let hi = residuals.max().unwrap_or(0).max(0);
        let last_index = i128::try_from(values.len() - start - 1).ok()?;
        let mid = intercept + slope * (last_index + i128::from(months_ahead));
        (slope, mid.max(0), lo, hi)
    };
    let width = hi - lo;
    let baseline = mid.max(latest);
    let confidence = if months < 3 || width > baseline {
        Confidence::Low
    } else if months < 5 || width * 4 > baseline {
        Confidence::Med
    } else {
        Confidence::High
    };
    Some(Fit {
        range: Range {
            low: quantity(mid + lo),
            mid: quantity(mid),
            high: quantity(mid + hi),
        },
        slope,
        months,
        confidence,
    })
}
