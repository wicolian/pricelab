//! what can go wrong when pricing a contract. every case is a bad input, never a panic.

/// why a contract or a price could not be worked out
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// a number that is not a plain decimal, or has too many decimals
    #[error("not a valid number: {0}")]
    Number(String),
    /// a contract or plan that does not hold together; the text says what to fix
    #[error("{0}")]
    Invalid(String),
    /// an amount too large for whole cents in 64 bits
    #[error("an amount is too large to bill")]
    Overflow,
    /// a date the calendar cannot reach
    #[error("a date is out of range")]
    Date,
}
