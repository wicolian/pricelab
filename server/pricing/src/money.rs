//! money and quantities as integers. no floats touch a bill.
//!
//! - an amount on a bill is [`Cents`]: whole cents of the plan's currency.
//! - a price per unit is a [`Rate`]: millionths of a cent, so $0.81 is `81_000_000`
//!   and a per-request price of $0.000054 is exact (`5_400`).
//! - a quantity is a [`Qty`]: millionths of a unit, so 500.823 units is `500_823_000`.
//!
//! every division says how it rounds ([`Rounding`]). amounts are worked out exactly
//! (in millionths of a millionth of a cent) and rounded once per invoice line.

use crate::error::Error;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;

/// whole cents of the plan's currency
pub type Cents = i64;

/// one unit, one cent or one dollar cent-part in millionths
pub const MICRO: i64 = 1_000_000;

/// an exact amount: cents times `MICRO * MICRO`. a quantity in millionths times a rate in
/// millionths of a cent lands here without rounding
pub(crate) const EXACT: i128 = (MICRO as i128) * (MICRO as i128);

/// how a division that does not come out even is rounded
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rounding {
    /// to the nearest, a half away from zero: 0.5 cent is 1 cent
    #[default]
    HalfUp,
    /// to the nearest, a half to the even neighbour (banker's rounding)
    HalfEven,
    /// away from zero
    Up,
    /// toward zero
    Down,
}

/// `n / d` rounded by `r`. `d` must be above zero; it always is in this crate
pub(crate) fn div_round(n: i128, d: i128, r: Rounding) -> i128 {
    if d <= 0 {
        return 0;
    }
    let q = n.div_euclid(d);
    let rem = n.rem_euclid(d);
    if rem == 0 {
        return q;
    }
    let negative = n < 0;
    match r {
        Rounding::Down => {
            if negative {
                q + 1
            } else {
                q
            }
        }
        Rounding::Up => {
            if negative {
                q
            } else {
                q + 1
            }
        }
        Rounding::HalfUp | Rounding::HalfEven => {
            // the remainder against what is left of the divisor, never doubled: no overflow
            let other = d - rem;
            if rem > other {
                q + 1
            } else if rem < other {
                q
            } else if r == Rounding::HalfUp {
                if negative { q } else { q + 1 }
            } else if q.rem_euclid(2) == 0 {
                q
            } else {
                q + 1
            }
        }
    }
}

/// an exact amount rounded to cents (the bill always goes through [`to_cents_kept`])
///
/// # Errors
/// [`Error::Overflow`] when the amount does not fit in an `i64` of cents
#[cfg(test)]
pub(crate) fn to_cents(exact: i128, r: Rounding) -> Result<Cents, Error> {
    to_cents_kept(exact, &Keep::ALL, r)
}

/// what is left of an amount after discounts: a product of fractions `num / den`, each one
/// discount, each reduced. discounts multiply, and the factor is applied to the exact line
/// amount, so a line is still rounded once. any number of discounts stays exact
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Keep {
    parts: Vec<(u64, u64)>,
}

impl Keep {
    /// no discount
    pub(crate) const ALL: Keep = Keep { parts: Vec::new() };

    /// this factor with `bps` basis points more off (1000 = 10%)
    pub(crate) fn less_bps(mut self, bps: u32) -> Keep {
        let kept = 10_000 - u64::from(bps.min(10_000));
        let g = gcd(kept, 10_000);
        self.parts.push((kept / g, 10_000 / g));
        self
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

/// a whole number of any size, for the one exact step where discounts stack: base 2^64 digits,
/// lowest first
#[derive(Debug, Clone, PartialEq, Eq)]
struct Big(Vec<u64>);

impl Big {
    fn new(v: u128) -> Big {
        let mut b = Big(vec![low(v), low(v >> 64)]);
        b.trim();
        b
    }

    fn trim(&mut self) {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    fn mul(&mut self, m: u64) {
        let mut carry = 0_u128;
        for d in &mut self.0 {
            let v = u128::from(*d) * u128::from(m) + carry;
            *d = low(v);
            carry = v >> 64;
        }
        if carry > 0 {
            self.0.push(low(carry));
        }
        self.trim();
    }

    /// divide in place, rounding down; `d` is above zero
    fn div(&mut self, d: u64) {
        let mut rem = 0_u128;
        for x in self.0.iter_mut().rev() {
            let v = (rem << 64) | u128::from(*x);
            *x = low(v / u128::from(d));
            rem = v % u128::from(d);
        }
        self.trim();
    }

    /// `self - o`, for `o` at or below `self`
    fn sub(&mut self, o: &Big) {
        let mut borrow = false;
        for (i, x) in self.0.iter_mut().enumerate() {
            let (v, b1) = x.overflowing_sub(o.0.get(i).copied().unwrap_or(0));
            let (v, b2) = v.overflowing_sub(u64::from(borrow));
            *x = v;
            borrow = b1 || b2;
        }
        self.trim();
    }

    fn cmp(&self, o: &Big) -> std::cmp::Ordering {
        self.0
            .len()
            .cmp(&o.0.len())
            .then_with(|| self.0.iter().rev().cmp(o.0.iter().rev()))
    }

    fn to_u64(&self) -> Option<u64> {
        match self.0.as_slice() {
            [] => Some(0),
            [x] => Some(*x),
            _ => None,
        }
    }
}

/// the low 64 bits
fn low(v: u128) -> u64 {
    u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0)
}

/// `exact * num * keep / (EXACT * den)` in cents, rounded once by `r` on the exact value.
/// [`Error::Overflow`] only when the rounded result does not fit in an `i64` of cents
fn kept_cents(exact: i128, num: i64, den: i64, keep: &Keep, r: Rounding) -> Result<Cents, Error> {
    let negative = (exact < 0) != (num < 0);
    let mut n = Big::new(exact.unsigned_abs());
    n.mul(num.unsigned_abs());
    for (kn, _) in &keep.parts {
        n.mul(*kn);
    }
    // the divisor as small factors: EXACT, the period's days, each discount's denominator
    let parts: Vec<u64> = [
        MICRO.unsigned_abs(),
        MICRO.unsigned_abs(),
        den.unsigned_abs(),
    ]
    .into_iter()
    .chain(keep.parts.iter().map(|(_, kd)| *kd))
    .collect();
    let mut d = Big::new(1);
    // the quotient by one small factor at a time (rounding down each time is the same as
    // rounding down once), then the remainder from it
    let mut q = n.clone();
    for m in &parts {
        d.mul(*m);
        q.div(*m);
    }
    let mut back = q.clone();
    for m in &parts {
        back.mul(*m);
    }
    let mut rem = n;
    rem.sub(&back);
    let whole = q.to_u64().ok_or(Error::Overflow)?;
    // the size rounded by `r`; the sign goes on after, so a half is away from zero
    let up = if rem.is_zero() {
        false
    } else {
        match r {
            Rounding::Down => false,
            Rounding::Up => true,
            Rounding::HalfUp | Rounding::HalfEven => {
                // the remainder against what is left of the divisor, never doubled
                let mut other = d;
                other.sub(&rem);
                match rem.cmp(&other) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Less => false,
                    std::cmp::Ordering::Equal => r == Rounding::HalfUp || whole % 2 == 1,
                }
            }
        }
    };
    let size = i128::from(whole) + i128::from(up);
    i64::try_from(if negative { -size } else { size }).map_err(|_| Error::Overflow)
}

/// `a + b`, or [`Error::Overflow`]
pub(crate) fn add<T: num::Checked>(a: T, b: T) -> Result<T, Error> {
    a.checked(b).ok_or(Error::Overflow)
}

/// the sum of `items`, or [`Error::Overflow`]
pub(crate) fn sum<T: num::Checked + Default>(
    items: impl IntoIterator<Item = T>,
) -> Result<T, Error> {
    items.into_iter().try_fold(T::default(), add)
}

pub(crate) mod num {
    /// a whole number type with a checked add
    pub trait Checked: Copy {
        fn checked(self, other: Self) -> Option<Self>;
    }
    impl Checked for i64 {
        fn checked(self, other: i64) -> Option<i64> {
            self.checked_add(other)
        }
    }
    impl Checked for i128 {
        fn checked(self, other: i128) -> Option<i128> {
            self.checked_add(other)
        }
    }
}

/// an exact amount less a discount factor, rounded to cents once
///
/// # Errors
/// [`Error::Overflow`] when the amount does not fit
pub(crate) fn to_cents_kept(exact: i128, keep: &Keep, r: Rounding) -> Result<Cents, Error> {
    kept_cents(exact, 1, 1, keep, r)
}

/// a price per unit, in millionths of a cent. written and read as dollars: `"0.81"`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rate(pub i64);

/// a quantity in millionths of a unit. written and read as units: `"500.823"`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Qty(pub i64);

impl Rate {
    /// a rate of whole cents per unit, for a number written in code. for a number that comes
    /// from input use [`Rate::try_cents`]
    ///
    /// # Panics
    /// past about $92 billion a unit, which no written price reaches
    #[must_use]
    pub const fn cents(c: i64) -> Rate {
        Rate(c * MICRO)
    }

    /// a rate of whole cents per unit
    ///
    /// # Errors
    /// [`Error::Overflow`] when the rate does not fit
    pub fn try_cents(c: i64) -> Result<Rate, Error> {
        c.checked_mul(MICRO).map(Rate).ok_or(Error::Overflow)
    }

    /// a rate from a dollar figure such as `"0.81"` (up to 8 decimals)
    ///
    /// # Errors
    /// [`Error::Number`] when the text is not a plain decimal or has too many decimals
    pub fn dollars(s: &str) -> Result<Rate, Error> {
        parse_fixed(s, 8).map(Rate)
    }

    /// the same rate with `bps` basis points off (1000 = 10%), rounded half up to the millionth of a cent
    #[must_use]
    pub fn less_bps(self, bps: u32) -> Rate {
        let kept = 10_000_i128 - i128::from(bps.min(10_000));
        Rate(
            i64::try_from(div_round(
                i128::from(self.0) * kept,
                10_000,
                Rounding::HalfUp,
            ))
            .unwrap_or(self.0),
        )
    }
}

impl Qty {
    /// a quantity of whole units, for a number written in code. for a number that comes from
    /// input use [`Qty::try_units`]
    ///
    /// # Panics
    /// past about 9.2 trillion units, which no written quantity reaches
    #[must_use]
    pub const fn units(n: i64) -> Qty {
        Qty(n * MICRO)
    }

    /// a quantity of whole units
    ///
    /// # Errors
    /// [`Error::Overflow`] when the quantity does not fit
    pub fn try_units(n: i64) -> Result<Qty, Error> {
        n.checked_mul(MICRO).map(Qty).ok_or(Error::Overflow)
    }

    /// a quantity from text such as `"500.823"` (up to 6 decimals)
    ///
    /// # Errors
    /// [`Error::Number`] when the text is not a plain decimal or has too many decimals
    pub fn parse(s: &str) -> Result<Qty, Error> {
        parse_fixed(s, 6).map(Qty)
    }

    #[must_use]
    pub fn is_zero(self) -> bool {
        self.0 == 0
    }
}

/// the exact amount of `q` units at `rate`
pub(crate) fn exact(q: Qty, rate: Rate) -> i128 {
    i128::from(q.0) * i128::from(rate.0)
}

/// a whole number of cents as an exact amount
pub(crate) fn exact_cents(c: Cents) -> i128 {
    i128::from(c) * EXACT
}

/// a fraction of an exact amount, rounded to the cent: `amount * num / den`
pub(crate) fn share(exact_amount: i128, num: i64, den: i64, r: Rounding) -> Result<Cents, Error> {
    share_kept(exact_amount, num, den, &Keep::ALL, r)
}

/// a fraction of an exact amount less a discount factor, rounded to the cent once
pub(crate) fn share_kept(
    exact_amount: i128,
    num: i64,
    den: i64,
    keep: &Keep,
    r: Rounding,
) -> Result<Cents, Error> {
    if den <= 0 {
        return Err(Error::Invalid("a period with no days".into()));
    }
    kept_cents(exact_amount, num, den, keep, r)
}

pub(crate) fn parse_fixed(s: &str, scale: u32) -> Result<i64, Error> {
    let bad = || Error::Number(s.to_string());
    let t = s.trim().replace('_', "");
    let (negative, t) = match t.strip_prefix('-') {
        Some(rest) => (true, rest.to_string()),
        None => (false, t),
    };
    let (int, frac) = t.split_once('.').unwrap_or((t.as_str(), ""));
    if (int.is_empty() && frac.is_empty())
        || !int.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let scale_len = usize::try_from(scale).map_err(|_| bad())?;
    if frac.len() > scale_len {
        return Err(Error::Number(format!("{s} has more than {scale} decimals")));
    }
    let int_v: i128 = if int.is_empty() {
        0
    } else {
        int.parse().map_err(|_| bad())?
    };
    let padded = format!("{frac:0<scale_len$}");
    let frac_v: i128 = if padded.is_empty() {
        0
    } else {
        padded.parse().map_err(|_| bad())?
    };
    let v = int_v
        .checked_mul(10_i128.pow(scale))
        .and_then(|x| x.checked_add(frac_v))
        .ok_or_else(bad)?;
    let v = if negative { -v } else { v };
    i64::try_from(v).map_err(|_| bad())
}

/// `v / 10^scale` as text, with at least `min` decimals and no trailing zeros past them
fn fmt_fixed(v: i64, scale: u32, min: usize, group: bool) -> String {
    let p = 10_i64.pow(scale);
    let sign = if v < 0 { "-" } else { "" };
    let a = v.unsigned_abs();
    let p_u = p.unsigned_abs();
    let int = a / p_u;
    let width = usize::try_from(scale).unwrap_or(0);
    let mut frac = format!("{:0width$}", a % p_u);
    while frac.len() > min && frac.ends_with('0') {
        frac.pop();
    }
    let int = if group { grouped(int) } else { int.to_string() };
    if frac.is_empty() {
        format!("{sign}{int}")
    } else {
        format!("{sign}{int}.{frac}")
    }
}

fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// cents as dollars for a person: `$1,234.56`, `-$5.00`
#[must_use]
pub fn fmt_cents(c: Cents) -> String {
    let s = fmt_fixed(c, 2, 2, true);
    match s.strip_prefix('-') {
        Some(rest) => format!("-${rest}"),
        None => format!("${s}"),
    }
}

/// a rate as dollars for a person: `$0.81`, `$0.000054`
#[must_use]
pub fn fmt_rate(r: Rate) -> String {
    let s = fmt_fixed(r.0, 8, 2, true);
    match s.strip_prefix('-') {
        Some(rest) => format!("-${rest}"),
        None => format!("${s}"),
    }
}

/// a quantity for a person: `500.823`, `10,000`
#[must_use]
pub fn fmt_qty(q: Qty) -> String {
    fmt_fixed(q.0, 6, 0, true)
}

impl fmt::Display for Qty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&fmt_fixed(self.0, 6, 0, false))
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&fmt_fixed(self.0, 8, 2, false))
    }
}

impl Serialize for Rate {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl Serialize for Qty {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

/// reads a decimal from a json string or a json number
struct Fixed(u32);

impl de::Visitor<'_> for Fixed {
    type Value = i64;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a decimal number with up to {} decimals, as text or a number",
            self.0
        )
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<i64, E> {
        parse_fixed(v, self.0).map_err(E::custom)
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<i64, E> {
        parse_fixed(&v.to_string(), self.0).map_err(E::custom)
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<i64, E> {
        parse_fixed(&v.to_string(), self.0).map_err(E::custom)
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<i64, E> {
        // the shortest text that reads back as the same float: 0.81 is "0.81"
        parse_fixed(&v.to_string(), self.0).map_err(E::custom)
    }
}

impl<'de> Deserialize<'de> for Rate {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Rate, D::Error> {
        d.deserialize_any(Fixed(8)).map(Rate)
    }
}

impl<'de> Deserialize<'de> for Qty {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Qty, D::Error> {
        d.deserialize_any(Fixed(6)).map(Qty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_rounding_rule_on_halves_and_negatives() {
        let cases = [
            (Rounding::HalfUp, [3, 2, -3, -2, 3]),
            (Rounding::HalfEven, [2, 2, -2, -2, 3]),
            (Rounding::Up, [3, 3, -3, -3, 3]),
            (Rounding::Down, [2, 2, -2, -2, 2]),
        ];
        for (r, want) in cases {
            // 2.5, 2.25, -2.5, -2.25, 2.75
            let got = [
                div_round(25, 10, r),
                div_round(225, 100, r),
                div_round(-25, 10, r),
                div_round(-225, 100, r),
                div_round(275, 100, r),
            ];
            assert_eq!(got, want.map(i128::from), "{r:?}");
        }
    }

    #[test]
    fn decimals_read_and_write_without_floats() {
        assert_eq!(Rate::dollars("0.81").unwrap(), Rate(81_000_000));
        assert_eq!(Rate::dollars("0.000054").unwrap(), Rate(5_400));
        assert_eq!(
            Rate::dollars("0.90").unwrap().less_bps(1_000),
            Rate::dollars("0.81").unwrap()
        );
        assert_eq!(Qty::parse("500.823").unwrap(), Qty(500_823_000));
        assert!(Rate::dollars("0.000000001").is_err());
        assert!(Qty::parse("1e3").is_err());
        assert_eq!(fmt_cents(123_456), "$1,234.56");
        assert_eq!(fmt_cents(-500), "-$5.00");
        assert_eq!(fmt_rate(Rate(5_400)), "$0.000054");
        assert_eq!(fmt_qty(Qty::units(10_000)), "10,000");
        let r: Rate = serde_json::from_str("0.81").unwrap();
        assert_eq!(r, Rate(81_000_000));
        assert_eq!(
            serde_json::to_string(&Qty(500_823_000)).unwrap(),
            "\"500.823\""
        );
    }
}
