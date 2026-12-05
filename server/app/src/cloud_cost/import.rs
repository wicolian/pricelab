#![forbid(unsafe_code)]

use super::{CloudExportFormat, CloudExportReceipt, Export, Row};
use chrono::{DateTime, Datelike, NaiveDate};
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read};
use utoipa::ToSchema;

pub const MAX_UPLOAD_BYTES: usize = 1_048_576;
const MAX_CSV_BYTES: u64 = 4 * 1_048_576;
const MAX_ROWS: usize = 10_000;
const MAX_COLUMNS: usize = 512;
const ATOMS_PER_CENT: i128 = 10_000_000_000_000_000;
const MAX_ABSOLUTE_CENTS: i128 = 1_000_000_000_000;

#[derive(Clone, Debug, Serialize, ToSchema, thiserror::Error)]
#[error("CSV row {row}, column {column}: {reason}")]
pub struct CloudRowError {
    pub row: u32,
    pub column: String,
    pub reason: CloudRowErrorReason,
}

#[derive(Clone, Copy, Debug, Serialize, ToSchema, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum CloudRowErrorReason {
    #[error("required column is missing")]
    MissingColumn,
    #[error("empty, duplicate or ambiguous header")]
    InvalidHeader,
    #[error("invalid CSV quoting")]
    InvalidQuote,
    #[error("expected the same number of columns as the header")]
    ColumnCount,
    #[error("invalid UTF-8 or CSV data")]
    InvalidRecord,
    #[error("expected a valid export date")]
    InvalidDate,
    #[error("charge is outside the requested UTC month")]
    OutsidePeriod,
    #[error("expected a finite USD amount with at most 18 fractional digits")]
    InvalidAmount,
    #[error("billing currency must be USD")]
    UnsupportedCurrency,
    #[error("expected unique string tags within the size limits")]
    InvalidTags,
    #[error("the export exceeds the supported absolute money range")]
    AmountLimit,
    #[error("the export must contain at least one cost row")]
    EmptyExport,
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error(transparent)]
    Row(#[from] CloudRowError),
    #[error("The upload exceeds the byte, row or column limit")]
    Limit,
    #[error("Send plain CSV or gzip-compressed CSV")]
    UnsupportedFormat,
}

fn error(row: u32, column: impl Into<String>, reason: CloudRowErrorReason) -> CloudRowError {
    CloudRowError {
        row,
        column: column.into(),
        reason,
    }
}

pub fn period(raw: &str) -> Option<NaiveDate> {
    if raw.len() != 7 || raw.as_bytes().get(4) != Some(&b'-') {
        return None;
    }
    let date = NaiveDate::parse_from_str(&format!("{raw}-01"), "%Y-%m-%d").ok()?;
    ((1..=9999).contains(&date.year()) && date.format("%Y-%m").to_string() == raw).then_some(date)
}

fn date(raw: &str, format: CloudExportFormat) -> Option<NaiveDate> {
    let day = NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok();
    if format == CloudExportFormat::AwsCur {
        day.or_else(|| {
            DateTime::parse_from_rfc3339(raw)
                .ok()
                .map(|d| d.to_utc().date_naive())
        })
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|d| d.date())
        })
    } else {
        day.or_else(|| NaiveDate::parse_from_str(raw, "%m/%d/%Y").ok())
    }
}

fn decimal_atoms(raw: &str) -> Option<i128> {
    if raw.is_empty() || raw.len() > 64 {
        return None;
    }
    let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (raw, 0),
    };
    let negative = mantissa.starts_with('-');
    let unsigned = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Some(0);
    }
    let trimmed = significant.trim_end_matches('0');
    let trailing = i32::try_from(significant.len() - trimmed.len()).ok()?;
    let scale = 18_i32
        .checked_add(exponent)?
        .checked_sub(i32::try_from(fraction.len()).ok()?)?
        .checked_add(trailing)?;
    let amount = trimmed
        .parse::<i128>()
        .ok()?
        .checked_mul(10_i128.checked_pow(u32::try_from(scale).ok()?)?)?;
    Some(if negative { -amount } else { amount })
}

fn round_cents(atoms: i128) -> i128 {
    (atoms + atoms.signum() * (ATOMS_PER_CENT / 2)) / ATOMS_PER_CENT
}

// Truncate signed lines, then apply the file total's rounding difference to
// the largest signed remainders. Original record order breaks ties.
fn reconcile(atoms: &[i128]) -> (i64, Vec<i64>) {
    let total = round_cents(atoms.iter().sum());
    let mut cents: Vec<_> = atoms.iter().map(|amount| amount / ATOMS_PER_CENT).collect();
    let remaining = total - cents.iter().sum::<i128>();
    let mut order: Vec<_> = atoms.iter().enumerate().collect();
    order.sort_unstable_by_key(|(index, amount)| {
        (-(**amount % ATOMS_PER_CENT) * remaining.signum(), *index)
    });
    for (position, (index, _)) in order.into_iter().enumerate() {
        if position as i128 >= remaining.abs() {
            break;
        }
        cents[index] += remaining.signum();
    }
    // The caller has bounded the sum of absolute cents before this conversion.
    (
        i64::try_from(total).unwrap_or_default(),
        cents
            .into_iter()
            .map(|n| i64::try_from(n).unwrap_or_default())
            .collect(),
    )
}

#[derive(Default)]
struct Tags(BTreeMap<String, String>);

impl<'de> Deserialize<'de> for Tags {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TagVisitor;
        impl<'de> serde::de::Visitor<'de> for TagVisitor {
            type Value = Tags;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("unique string tags")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Tags, A::Error> {
                let mut tags = Tags::default();
                while let Some((key, value)) = map.next_entry::<String, String>()? {
                    tags.add(key, value).map_err(serde::de::Error::custom)?;
                }
                Ok(tags)
            }
        }
        deserializer.deserialize_map(TagVisitor)
    }
}

impl Tags {
    fn add(&mut self, key: String, value: String) -> Result<(), CloudRowErrorReason> {
        if self.0.len() >= 100
            || !super::valid_text(&key)
            || value.len() > 256
            || value.chars().any(char::is_control)
            || self.0.insert(key, value).is_some()
        {
            return Err(CloudRowErrorReason::InvalidTags);
        }
        Ok(())
    }

    fn parse(raw: &str, aws: bool) -> Result<Self, CloudRowErrorReason> {
        if raw.is_empty() {
            return Ok(Self::default());
        }
        if raw.len() > 16_384 {
            return Err(CloudRowErrorReason::InvalidTags);
        }
        let json = if !aws && !raw.starts_with('{') {
            format!("{{{raw}}}")
        } else {
            raw.to_string()
        };
        if let Ok(tags) = serde_json::from_str(&json) {
            return Ok(tags);
        }
        // Some CSV exports serialise a map as key=value pairs. For arbitrary
        // punctuation in values, use the individually projected AWS columns.
        if aws && let Some(map) = raw.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            let mut tags = Self::default();
            for pair in map.split(", ") {
                let (key, value) = pair
                    .split_once('=')
                    .ok_or(CloudRowErrorReason::InvalidTags)?;
                if key.contains(['"', ',', '{', '}']) || value.contains(['"', '=', ',', '{', '}']) {
                    return Err(CloudRowErrorReason::InvalidTags);
                }
                tags.add(key.to_owned(), value.to_owned())?;
            }
            return Ok(tags);
        }
        Err(CloudRowErrorReason::InvalidTags)
    }
}

struct Columns<'a> {
    date: (usize, &'a str),
    amount: (usize, &'a str),
    currency: (usize, &'a str),
    tags: Option<(usize, &'a str)>,
    projected_tags: Vec<(usize, String)>,
}

fn header<'a>(
    headers: &'a csv::StringRecord,
    names: &[&str],
    required: bool,
) -> Result<Option<(usize, &'a str)>, CloudRowError> {
    let mut matches = headers
        .iter()
        .enumerate()
        .filter(|(_, h)| names.contains(h));
    let column = matches.next();
    if matches.next().is_some() {
        return Err(error(1, names[0], CloudRowErrorReason::InvalidHeader));
    }
    if required && column.is_none() {
        return Err(error(1, names[0], CloudRowErrorReason::MissingColumn));
    }
    Ok(column)
}

fn columns(
    headers: &csv::StringRecord,
    format: CloudExportFormat,
) -> Result<Columns<'_>, CloudRowError> {
    let mut names = std::collections::BTreeSet::new();
    for h in headers {
        if h.trim().is_empty() || !names.insert(h) {
            return Err(error(1, "header", CloudRowErrorReason::InvalidHeader));
        }
    }
    let aws = format == CloudExportFormat::AwsCur;
    let (date, amount, currency, tags): (&[_], &[_], &[_], &[_]) = if aws {
        (
            &["line_item_usage_start_date"],
            &["line_item_unblended_cost"],
            &["line_item_currency_code"],
            &["resource_tags"],
        )
    } else {
        (
            &["Date"],
            &["CostInBillingCurrency", "Cost"],
            &["BillingCurrency", "BillingCurrencyCode", "Currency"],
            &["Tags"],
        )
    };
    let required = |names: &[&str]| {
        header(headers, names, true)?
            .ok_or_else(|| error(1, names[0], CloudRowErrorReason::MissingColumn))
    };
    Ok(Columns {
        date: required(date)?,
        amount: required(amount)?,
        currency: required(currency)?,
        tags: match header(headers, tags, false)? {
            None if aws => header(headers, &["tags"], false)?,
            column => column,
        },
        projected_tags: if aws {
            headers
                .iter()
                .enumerate()
                .filter_map(|(index, name)| {
                    name.strip_prefix("resource_tags_user_")
                        .map(|tag| (index, format!("user:{tag}")))
                })
                .collect()
        } else {
            Vec::new()
        },
    })
}

fn parse_row(
    record: &csv::StringRecord,
    columns: &Columns<'_>,
    format: CloudExportFormat,
    month: NaiveDate,
) -> Result<(Row, i128), CloudRowError> {
    let row = record
        .position()
        .and_then(|p| u32::try_from(p.line()).ok())
        .unwrap_or(1);
    let get = |(index, _)| record.get(index).unwrap_or_default();
    let day = date(get(columns.date).trim(), format)
        .ok_or_else(|| error(row, columns.date.1, CloudRowErrorReason::InvalidDate))?;
    if day.year() != month.year() || day.month() != month.month() {
        return Err(error(
            row,
            columns.date.1,
            CloudRowErrorReason::OutsidePeriod,
        ));
    }
    if get(columns.currency).trim() != "USD" {
        return Err(error(
            row,
            columns.currency.1,
            CloudRowErrorReason::UnsupportedCurrency,
        ));
    }
    let atoms = decimal_atoms(get(columns.amount).trim())
        .ok_or_else(|| error(row, columns.amount.1, CloudRowErrorReason::InvalidAmount))?;
    let mut tags = match columns.tags {
        Some(column) => Tags::parse(get(column).trim(), format == CloudExportFormat::AwsCur)
            .map_err(|e| error(row, column.1, e))?,
        None => Tags::default(),
    };
    for (index, key) in &columns.projected_tags {
        let value = get((*index, ""));
        if !value.is_empty() {
            tags.add(key.clone(), value.to_string())
                .map_err(|e| error(row, key, e))?;
        }
    }
    Ok((
        Row {
            number: row,
            day,
            cents: 0,
            tags: tags.0,
        },
        atoms,
    ))
}

fn csv_error(e: &csv::Error) -> CloudRowError {
    let row = e
        .position()
        .and_then(|p| u32::try_from(p.line()).ok())
        .unwrap_or(1);
    match e.kind() {
        csv::ErrorKind::UnequalLengths { .. } => {
            error(row, "record", CloudRowErrorReason::ColumnCount)
        }
        csv::ErrorKind::Utf8 { err, .. } => error(
            row,
            format!("field {}", err.field() + 1),
            CloudRowErrorReason::InvalidRecord,
        ),
        _ => error(row, "record", CloudRowErrorReason::InvalidRecord),
    }
}

// csv accepts stray quotes for compatibility. Imports require CSV quoting to
// be well formed before reading field values.
fn check_quotes(data: &[u8]) -> Result<(), CloudRowError> {
    #[derive(Clone, Copy)]
    enum Field {
        Start,
        Unquoted,
        Quoted,
        Quote,
    }
    let mut state = Field::Start;
    let mut row = 1;
    let mut column = 1;
    for &byte in data {
        let invalid = || {
            error(
                row,
                format!("field {column}"),
                CloudRowErrorReason::InvalidQuote,
            )
        };
        state = match (state, byte) {
            (Field::Quoted, b'"') => Field::Quote,
            (Field::Start | Field::Quote, b'"') | (Field::Quoted, _) => Field::Quoted,
            (_, b',') => {
                column += 1;
                Field::Start
            }
            (_, b'\r' | b'\n') => {
                column = 1;
                Field::Start
            }
            (Field::Unquoted, b'"') | (Field::Quote, _) => return Err(invalid()),
            _ => Field::Unquoted,
        };
        if byte == b'\n' {
            row += 1;
        }
    }
    if matches!(state, Field::Quoted) {
        return Err(error(
            row,
            format!("field {column}"),
            CloudRowErrorReason::InvalidQuote,
        ));
    }
    Ok(())
}

pub fn read(
    raw: &[u8],
    source: String,
    month: NaiveDate,
    format: CloudExportFormat,
) -> Result<Export, ImportError> {
    if raw.len() > MAX_UPLOAD_BYTES {
        return Err(ImportError::Limit);
    }
    if raw.starts_with(b"PAR1") || raw.starts_with(b"PK\x03\x04") {
        return Err(ImportError::UnsupportedFormat);
    }
    let mut inflated = Vec::new();
    let csv = if raw.starts_with(&[0x1f, 0x8b]) {
        MultiGzDecoder::new(raw)
            .take(MAX_CSV_BYTES + 1)
            .read_to_end(&mut inflated)
            .map_err(|_| ImportError::UnsupportedFormat)?;
        if inflated.len() as u64 > MAX_CSV_BYTES {
            return Err(ImportError::Limit);
        }
        inflated.as_slice()
    } else {
        raw
    };
    let csv = csv.strip_prefix(b"\xef\xbb\xbf").unwrap_or(csv);
    check_quotes(csv)?;
    let mut reader = csv::Reader::from_reader(csv);
    let headers = reader.headers().map_err(|e| csv_error(&e))?.clone();
    if headers.len() > MAX_COLUMNS {
        return Err(ImportError::Limit);
    }
    let columns = columns(&headers, format)?;
    let mut rows = Vec::new();
    let mut amounts = Vec::new();
    let mut absolute = 0_i128;
    for record in reader.records() {
        if rows.len() >= MAX_ROWS {
            return Err(ImportError::Limit);
        }
        let (row, amount) =
            parse_row(&record.map_err(|e| csv_error(&e))?, &columns, format, month)?;
        absolute = absolute
            .checked_add(amount.abs())
            .filter(|sum| *sum <= MAX_ABSOLUTE_CENTS * ATOMS_PER_CENT)
            .ok_or_else(|| {
                error(
                    row.number,
                    columns.amount.1,
                    CloudRowErrorReason::AmountLimit,
                )
            })?;
        rows.push(row);
        amounts.push(amount);
    }
    if rows.is_empty() {
        return Err(error(2, "record", CloudRowErrorReason::EmptyExport).into());
    }
    let (total_cents, cents) = reconcile(&amounts);
    for (row, cents) in rows.iter_mut().zip(cents) {
        row.cents = cents;
    }
    Ok(Export {
        receipt: CloudExportReceipt {
            source,
            period: month,
            format,
            total_cents,
            rows: rows.len(),
            file_sha256: hex::encode(Sha256::digest(raw)),
        },
        csv_bytes: csv.len(),
        rows,
    })
}
