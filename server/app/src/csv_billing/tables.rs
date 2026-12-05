use super::{ACCOUNT, Dataset};
use chrono::{NaiveDate, Utc};
use pricelab_core::{
    engine::{Qty, Rate},
    levers::{Facts, MeterDay, MeterRule, Overdue, UsageLine},
    snapshot::{Customer, DAY, Meter, Month, Snapshot, WINDOW, Window},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};
use utoipa::ToSchema;

const MAX_CENTS: i64 = 10_000_000_000;
const MAX_QTY_MICROS: i64 = 1_000_000_000_000;

#[derive(Debug, Serialize, ToSchema, thiserror::Error)]
#[error("{file} row {row}, {column}: {reason}")]
#[schema(as = BillingImportRowError)]
pub struct RowError {
    pub file: &'static str,
    pub row: usize,
    pub column: String,
    pub reason: &'static str,
}

fn issue(
    file: &'static str,
    row: usize,
    column: impl Into<String>,
    reason: &'static str,
) -> RowError {
    RowError {
        file,
        row,
        column: column.into(),
        reason,
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = BillingImportBundle)]
pub struct Bundle {
    /// UTC snapshot date YYYY-MM-DD. The 90-day window ends at the start of this day.
    pub as_of: String,
    pub customers: Vec<Person>,
    pub prices: Vec<Price>,
    pub invoices: Vec<Invoice>,
    pub usage: Vec<Usage>,
    #[serde(default)]
    pub invoice_lines: Vec<Line>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = BillingImportCustomer)]
pub struct Person {
    id: String,
    name: String,
    price_id: Option<String>,
    subscription_id: Option<String>,
    quantity: i64,
    status: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = BillingImportSubscriptionStatus)]
enum Subscription {
    None,
    Active,
    Trialing,
    PastDue,
    Unpaid,
}

impl Subscription {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Active => "active",
            Self::Trialing => "trialing",
            Self::PastDue => "past_due",
            Self::Unpaid => "unpaid",
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = BillingImportPrice)]
pub struct Price {
    id: String,
    plan: String,
    name: String,
    /// Recurring list amount for one unit in integer USD cents per month.
    monthly_cents: i64,
    meter: Option<String>,
    meter_formula: Option<Formula>,
    /// USD cents per metered unit as decimal text, with up to six decimal places.
    meter_rate_cents: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = BillingImportMeterFormula)]
enum Formula {
    Count,
    Sum,
    SumValue,
    Last,
}

impl Formula {
    fn as_str(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
            Self::SumValue => "sum_value",
            Self::Last => "last",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = BillingImportInvoiceStatus)]
enum InvoiceStatus {
    Paid,
    Open,
    Uncollectible,
    Draft,
    Void,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = BillingImportInvoice)]
pub struct Invoice {
    id: String,
    customer_id: String,
    /// UTC Unix seconds.
    created: i64,
    status: InvoiceStatus,
    total_cents: i64,
    paid_cents: i64,
    /// UTC Unix seconds. Open invoices also require `remaining_cents`.
    due: Option<i64>,
    remaining_cents: Option<i64>,
}

impl Invoice {
    fn included(&self) -> bool {
        !matches!(self.status, InvoiceStatus::Draft | InvoiceStatus::Void)
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = BillingImportUsage)]
pub struct Usage {
    customer_id: String,
    meter: String,
    /// UTC Unix seconds at the start of a day in the snapshot window.
    day: i64,
    /// Nonnegative decimal text with up to six decimal places.
    quantity: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = BillingImportInvoiceLine)]
pub struct Line {
    id: String,
    invoice_id: String,
    price_id: String,
    period_start: i64,
    period_end: i64,
    /// Nonnegative decimal text with up to six decimal places.
    quantity: String,
}

const CUSTOMERS: &[&str] = &[
    "id",
    "name",
    "price_id",
    "subscription_id",
    "quantity",
    "status",
];
const PRICES: &[&str] = &[
    "id",
    "plan",
    "name",
    "monthly_cents",
    "meter",
    "meter_formula",
    "meter_rate_cents",
];
const INVOICES: &[&str] = &[
    "id",
    "customer_id",
    "created",
    "status",
    "total_cents",
    "paid_cents",
    "due",
    "remaining_cents",
];
const USAGE: &[&str] = &["customer_id", "meter", "day", "quantity"];
const LINES: &[&str] = &[
    "id",
    "invoice_id",
    "price_id",
    "period_start",
    "period_end",
    "quantity",
];

pub fn read_csv(as_of: String, files: &BTreeMap<String, Vec<u8>>) -> Result<Bundle, RowError> {
    let read = |file| {
        files
            .get(file)
            .map(Vec::as_slice)
            .ok_or_else(|| issue(file, 1, "file", "Attach this CSV file"))
    };
    Ok(Bundle {
        as_of,
        customers: table("customers", read("customers")?, CUSTOMERS)?,
        prices: table("prices", read("prices")?, PRICES)?,
        invoices: table("invoices", read("invoices")?, INVOICES)?,
        usage: table("usage", read("usage")?, USAGE)?,
        invoice_lines: files
            .get("invoice_lines")
            .map(|s| table("invoice_lines", s, LINES))
            .transpose()?
            .unwrap_or_default(),
    })
}

// The csv reader deliberately accepts malformed quoting. Reject ambiguous input before decoding
// fields, while leaving escaping and typed CSV deserialization to the crate.
fn check_quotes(file: &'static str, input: &[u8], names: &[&str]) -> Result<(), RowError> {
    enum State {
        Start,
        Plain,
        Quoted,
        Closed,
    }
    let mut state = State::Start;
    let (mut row, mut col) = (1, 0);
    let mut bytes = input.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        let error = |reason| {
            issue(
                file,
                row,
                names.get(col).copied().unwrap_or("record"),
                reason,
            )
        };
        match (&state, byte) {
            (State::Quoted, b'"') => state = State::Closed,
            (State::Quoted, _) => {}
            (State::Closed | State::Start, b'"') => state = State::Quoted,
            (_, b',') => {
                col += 1;
                state = State::Start;
            }
            (_, b'\r' | b'\n') => {
                if byte == b'\r' && bytes.next_if_eq(&b'\n').is_none() {
                    return Err(error("Use LF or CRLF line endings"));
                }
                if matches!(state, State::Start) && col == 0 {
                    return Err(error("Remove the empty record"));
                }
                row += 1;
                col = 0;
                state = State::Start;
            }
            (State::Closed, _) => {
                return Err(error("Follow a closing quote with a comma or line ending"));
            }
            (_, b'"') => {
                return Err(error(
                    "Quote the whole field and double any quote inside it",
                ));
            }
            _ => state = State::Plain,
        }
    }
    if matches!(state, State::Quoted) {
        return Err(issue(
            file,
            row,
            names.get(col).copied().unwrap_or("record"),
            "Close the quoted field",
        ));
    }
    Ok(())
}

fn table<T: DeserializeOwned>(
    file: &'static str,
    input: &[u8],
    names: &[&str],
) -> Result<Vec<T>, RowError> {
    let input = input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(input);
    check_quotes(file, input, names)?;
    let mut reader = csv::Reader::from_reader(input);
    let header = reader
        .headers()
        .map_err(|_| issue(file, 1, "header", "Read the documented CSV header"))?
        .clone();
    if !header.iter().eq(names.iter().copied()) {
        return Err(issue(
            file,
            1,
            "header",
            "Use the documented header and column order",
        ));
    }
    reader
        .records()
        .enumerate()
        .map(|(i, result)| {
            let row = i + 2;
            let record = result.map_err(|error| match error.kind() {
                csv::ErrorKind::Utf8 { err, .. } => issue(
                    file,
                    row,
                    names.get(err.field()).copied().unwrap_or("record"),
                    "Save the field as UTF-8",
                ),
                _ => issue(
                    file,
                    row,
                    "record",
                    "Use the same number of fields as the header",
                ),
            })?;
            record.deserialize(Some(&header)).map_err(|e| {
                let field = match e.kind() {
                    csv::ErrorKind::Deserialize { err, .. } => err
                        .field()
                        .and_then(|f| usize::try_from(f).ok())
                        .and_then(|f| names.get(f))
                        .copied(),
                    _ => None,
                };
                issue(
                    file,
                    row,
                    field.unwrap_or("record"),
                    "Use the documented value type and allowed values",
                )
            })
        })
        .collect()
}

type ErrorAt<'a> = dyn Fn(&'static str, &'static str) -> RowError + 'a;

fn check(
    valid: bool,
    col: &'static str,
    reason: &'static str,
    at: &ErrorAt<'_>,
) -> Result<(), RowError> {
    if valid { Ok(()) } else { Err(at(col, reason)) }
}

fn id_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn name_valid(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= 180 && !name.chars().any(char::is_control)
}

fn fixed(s: &str, col: &'static str, at: &ErrorAt<'_>) -> Result<Qty, RowError> {
    let (whole, fraction) = s.split_once('.').map_or((s, None), |(i, f)| (i, Some(f)));
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if digits(whole)
        && fraction.is_none_or(|f| f.len() <= 6 && digits(f))
        && let Ok(q) = Qty::parse(s)
        && q.0 <= MAX_QTY_MICROS
    {
        return Ok(q);
    }
    Err(at(
        col,
        "Use a decimal between 0 and 1000000 with at most six decimal places",
    ))
}

fn windows(as_of: &str) -> Result<(i64, Vec<Window>), RowError> {
    let now = Utc::now().date_naive();
    let min = NaiveDate::from_ymd_opt(1971, 1, 1);
    let date = NaiveDate::parse_from_str(as_of, "%Y-%m-%d")
        .ok()
        .filter(|d| Some(*d) >= min && *d <= now && d.format("%Y-%m-%d").to_string() == as_of);
    let end = date
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| d.and_utc().timestamp())
        .ok_or_else(|| {
            issue(
                "manifest",
                1,
                "as_of",
                "Use YYYY-MM-DD between 1971-01-01 and today UTC",
            )
        })?;
    let label = |t| {
        chrono::DateTime::from_timestamp(t, 0)
            .map(|d| d.format("%b %-d").to_string())
            .unwrap_or_default()
    };
    Ok((
        end,
        (1..=3)
            .rev()
            .map(|i| {
                let start = end - i * WINDOW;
                let end = start + WINDOW;
                Window {
                    start,
                    end,
                    label: format!("{} to {}", label(start), label(end - DAY)),
                }
            })
            .collect(),
    ))
}

struct Book<'a> {
    from: i64,
    end: i64,
    customers: BTreeMap<&'a str, Customer>,
    prices: BTreeMap<&'a str, &'a Price>,
    invoices: BTreeMap<&'a str, &'a Invoice>,
    meters: BTreeMap<&'a str, (Formula, Option<&'a str>)>,
    rates: BTreeMap<&'a str, Rate>,
    facts: Facts,
}

impl<'a> Book<'a> {
    fn price(&mut self, p: &'a Price, at: &ErrorAt<'_>) -> Result<(), RowError> {
        check(
            id_valid(&p.id) && !self.prices.contains_key(p.id.as_str()),
            "id",
            "Use a unique price ID",
            at,
        )?;
        check(id_valid(&p.plan), "plan", "Use a short plan ID", at)?;
        check(
            name_valid(&p.name),
            "name",
            "Give the price a name of at most 180 characters",
            at,
        )?;
        check(
            (0..=MAX_CENTS).contains(&p.monthly_cents),
            "monthly_cents",
            "Use integer cents between 0 and 10000000000",
            at,
        )?;
        match (&p.meter, p.meter_formula, &p.meter_rate_cents) {
            (Some(meter), Some(formula), rate) => {
                check(id_valid(meter), "meter", "Use a short meter ID", at)?;
                check(
                    self.meters
                        .get(meter.as_str())
                        .is_none_or(|(f, _)| *f == formula),
                    "meter_formula",
                    "Use one formula per meter",
                    at,
                )?;
                self.meters
                    .entry(meter)
                    .and_modify(|(_, name)| {
                        if *name != Some(p.name.as_str()) {
                            *name = None;
                        }
                    })
                    .or_insert((formula, Some(&p.name)));
                if let Some(rate) = rate {
                    self.rates
                        .insert(&p.id, Rate(fixed(rate, "meter_rate_cents", at)?.0));
                }
            }
            (None, None, None) => {}
            _ => {
                return Err(at(
                    "meter",
                    "Set meter and meter_formula together; meter_rate_cents is optional",
                ));
            }
        }
        self.prices.insert(&p.id, p);
        Ok(())
    }

    fn customer(
        &mut self,
        p: &'a Person,
        subscriptions: &mut BTreeSet<&'a str>,
        at: &ErrorAt<'_>,
    ) -> Result<(), RowError> {
        check(
            id_valid(&p.id) && !self.customers.contains_key(p.id.as_str()),
            "id",
            "Use a unique customer ID",
            at,
        )?;
        check(
            name_valid(&p.name),
            "name",
            "Give the customer a name of at most 180 characters",
            at,
        )?;
        check(
            (1..=1_000_000).contains(&p.quantity),
            "quantity",
            "Use a whole number from 1 to 1000000",
            at,
        )?;
        let price = p
            .price_id
            .as_deref()
            .map(|id| {
                self.prices
                    .get(id)
                    .copied()
                    .ok_or_else(|| at("price_id", "Use an ID from prices"))
            })
            .transpose()?;
        check(
            (p.status == Subscription::None) == p.subscription_id.is_none(),
            "subscription_id",
            "Supply a subscription ID for a status other than none",
            at,
        )?;
        if let Some(id) = p.subscription_id.as_deref() {
            check(
                id_valid(id) && subscriptions.insert(id),
                "subscription_id",
                "Use a unique subscription ID",
                at,
            )?;
            check(
                price.is_some(),
                "price_id",
                "Supply a price for the subscription",
                at,
            )?;
        }
        let mrr = if p.subscription_id.is_some() {
            price.map_or(0, |v| v.monthly_cents * p.quantity)
        } else {
            0
        };
        check(
            mrr <= MAX_CENTS,
            "quantity",
            "The monthly price times quantity must fit within 10000000000 cents",
            at,
        )?;
        let customer = Customer {
            id: p.id.clone(),
            name: p.name.clone(),
            email: String::new(),
            country: String::new(),
            plan: price.map_or_else(|| "none".into(), |v| v.plan.clone()),
            plan_name: price.map_or_else(|| "none".into(), |v| v.name.clone()),
            price_id: p.price_id.clone().unwrap_or_default(),
            seats: p.quantity,
            quantity: p.quantity,
            items: usize::from(p.subscription_id.is_some()),
            mrr_cents: mrr,
            currency: "usd".into(),
            subscription_id: p.subscription_id.clone(),
            subscription_item_id: None,
            sub_status: p.status.as_str().into(),
            period_end: 0,
            test_clock: None,
            discount_coupon: None,
            schedule_id: None,
            months: vec![Month::default(); 3],
            metadata: BTreeMap::new(),
        };
        self.customers.insert(&p.id, customer);
        Ok(())
    }

    fn invoice(
        &mut self,
        i: &'a Invoice,
        oldest: &mut BTreeMap<&'a str, Overdue>,
        at: &ErrorAt<'_>,
    ) -> Result<(), RowError> {
        check(
            id_valid(&i.id) && !self.invoices.contains_key(i.id.as_str()),
            "id",
            "Use a unique invoice ID",
            at,
        )?;
        let c = self
            .customers
            .get_mut(i.customer_id.as_str())
            .ok_or_else(|| at("customer_id", "Use an ID from customers"))?;
        check(
            (0..self.end).contains(&i.created),
            "created",
            "Use Unix seconds before as_of",
            at,
        )?;
        check(
            (-MAX_CENTS..=MAX_CENTS).contains(&i.total_cents),
            "total_cents",
            "Use signed integer cents within 10000000000",
            at,
        )?;
        check(
            (0..=MAX_CENTS).contains(&i.paid_cents),
            "paid_cents",
            "Use nonnegative integer cents within 10000000000",
            at,
        )?;
        check(
            i.due
                .is_none_or(|d| chrono::DateTime::from_timestamp(d, 0).is_some() && d >= i.created),
            "due",
            "Use Unix seconds at or after created",
            at,
        )?;
        check(
            i.remaining_cents
                .is_none_or(|v| (0..=MAX_CENTS).contains(&v)),
            "remaining_cents",
            "Use nonnegative integer cents within 10000000000",
            at,
        )?;
        if i.status == InvoiceStatus::Open {
            let due = i
                .due
                .ok_or_else(|| at("due", "Supply the due time for an open invoice"))?;
            let remaining = i.remaining_cents.ok_or_else(|| {
                at(
                    "remaining_cents",
                    "Supply the remaining cents for an open invoice",
                )
            })?;
            if matches!(c.sub_status.as_str(), "past_due" | "unpaid")
                && due < self.end
                && remaining > 0
                && oldest
                    .get(i.customer_id.as_str())
                    .is_none_or(|o| (due, &i.id) < (o.due, &o.invoice))
            {
                oldest.insert(
                    &i.customer_id,
                    Overdue {
                        customer: c.id.clone(),
                        status: c.sub_status.clone(),
                        invoice: i.id.clone(),
                        due,
                        amount_due_cents: remaining,
                    },
                );
            }
        }
        if i.included()
            && let Some(month) = month_at(self.from, i.created).and_then(|n| c.months.get_mut(n))
        {
            month.billed_cents += i.total_cents;
            month.paid_cents += i.paid_cents;
            month.failed |= matches!(i.status, InvoiceStatus::Open | InvoiceStatus::Uncollectible);
            month.invoices.push(i.id.clone());
        }
        self.invoices.insert(&i.id, i);
        Ok(())
    }

    fn usage(
        &mut self,
        u: &'a Usage,
        seen: &mut BTreeSet<(&'a str, &'a str, i64)>,
        at: &ErrorAt<'_>,
    ) -> Result<(), RowError> {
        let c = self
            .customers
            .get_mut(u.customer_id.as_str())
            .ok_or_else(|| at("customer_id", "Use an ID from customers"))?;
        check(
            self.meters.contains_key(u.meter.as_str()),
            "meter",
            "Use a meter from prices",
            at,
        )?;
        check(
            u.day % DAY == 0,
            "day",
            "Use UTC midnight in Unix seconds",
            at,
        )?;
        let m = month_at(self.from, u.day)
            .and_then(|n| c.months.get_mut(n))
            .ok_or_else(|| at("day", "Use a day in the imported 90-day window"))?;
        check(
            seen.insert((&u.customer_id, &u.meter, u.day)),
            "day",
            "Use one daily total per customer and meter",
            at,
        )?;
        let qty = fixed(&u.quantity, "quantity", at)?;
        #[allow(clippy::cast_precision_loss)]
        // bounded below 2^53; snapshot usage is f64, lever facts keep Qty
        let units = qty.0 as f64 / 1_000_000.0;
        *m.usage.entry(u.meter.clone()).or_default() += units;
        self.facts.meter_days.push(MeterDay {
            customer: u.customer_id.clone(),
            meter: u.meter.clone(),
            day: u.day,
            value: qty,
        });
        Ok(())
    }

    fn line(
        &mut self,
        l: &'a Line,
        ids: &mut BTreeSet<&'a str>,
        at: &ErrorAt<'_>,
    ) -> Result<(), RowError> {
        check(
            id_valid(&l.id) && ids.insert(l.id.as_str()),
            "id",
            "Use a unique invoice line ID",
            at,
        )?;
        let i = self
            .invoices
            .get(l.invoice_id.as_str())
            .ok_or_else(|| at("invoice_id", "Use an ID from invoices"))?;
        let price = self
            .prices
            .get(l.price_id.as_str())
            .ok_or_else(|| at("price_id", "Use an ID from prices"))?;
        let meter = price
            .meter
            .as_ref()
            .ok_or_else(|| at("price_id", "Use a metered price"))?;
        check(
            (self.from..self.end).contains(&l.period_start),
            "period_start",
            "Start the period in the imported window",
            at,
        )?;
        check(
            l.period_end > l.period_start && l.period_end <= self.end,
            "period_end",
            "End after period_start and by as_of",
            at,
        )?;
        let quantity = fixed(&l.quantity, "quantity", at)?;
        if i.included() && i.created >= self.from {
            self.facts.usage_lines.push(UsageLine {
                customer: i.customer_id.clone(),
                meter: meter.clone(),
                invoice: i.id.clone(),
                period_start: l.period_start,
                period_end: l.period_end,
                quantity,
                rate: self.rates.get(l.price_id.as_str()).copied(),
            });
        }
        Ok(())
    }
}

fn month_at(from: i64, ts: i64) -> Option<usize> {
    ts.checked_sub(from)
        .filter(|d| *d >= 0)
        .and_then(|d| usize::try_from(d / WINDOW).ok())
}

pub fn prepare(bundle: &Bundle, csv: bool) -> Result<Dataset, RowError> {
    let (end, windows) = windows(&bundle.as_of)?;
    let mut book = Book {
        from: end - 3 * WINDOW,
        end,
        customers: BTreeMap::new(),
        prices: BTreeMap::new(),
        invoices: BTreeMap::new(),
        meters: BTreeMap::new(),
        rates: BTreeMap::new(),
        facts: Facts {
            overdue_read: true,
            lines_read: true,
            ..Facts::default()
        },
    };
    let row = |i| i + if csv { 2 } else { 1 };
    for (i, price) in bundle.prices.iter().enumerate() {
        book.price(price, &|c, r| issue("prices", row(i), c, r))?;
    }
    let mut subscriptions = BTreeSet::new();
    for (i, customer) in bundle.customers.iter().enumerate() {
        book.customer(customer, &mut subscriptions, &|c, r| {
            issue("customers", row(i), c, r)
        })?;
    }
    let mut oldest = BTreeMap::new();
    for (i, invoice) in bundle.invoices.iter().enumerate() {
        book.invoice(invoice, &mut oldest, &|c, r| {
            issue("invoices", row(i), c, r)
        })?;
    }
    book.facts.overdue = oldest.into_values().collect();
    let mut seen = BTreeSet::new();
    for (i, usage) in bundle.usage.iter().enumerate() {
        book.usage(usage, &mut seen, &|c, r| issue("usage", row(i), c, r))?;
    }
    let mut lines = BTreeSet::new();
    for (i, line) in bundle.invoice_lines.iter().enumerate() {
        book.line(line, &mut lines, &|c, r| {
            issue("invoice_lines", row(i), c, r)
        })?;
    }
    let meters = book
        .meters
        .into_iter()
        .map(|(event, (formula, name))| {
            book.facts.meters.push(MeterRule {
                event_name: event.into(),
                formula: formula.as_str().into(),
                rate: None,
            });
            Meter {
                id: event.into(),
                event_name: event.into(),
                display_name: name.unwrap_or(event).into(),
            }
        })
        .collect();
    let mut customers: Vec<_> = book.customers.into_values().collect();
    customers.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    Ok(Dataset {
        revision: uuid::Uuid::new_v4().to_string(),
        snapshot: Snapshot {
            account_id: ACCOUNT.into(),
            account_name: "Imported billing".into(),
            as_of: end,
            windows,
            meters,
            customers,
            synced_at: Utc::now().timestamp(),
            stripe_calls: 0,
            took_ms: 0,
        },
        facts: book.facts,
    })
}
