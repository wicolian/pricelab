"""Request and response types for the sandbox payment API."""

from __future__ import annotations

from typing import Any, TypedDict


class _QuoteCustomer(TypedDict, total=False):
    customer: str | None


class QuoteRequest(_QuoteCustomer):
    feature: str
    expected_cost_micros: int


class QuotedPrice(_QuoteCustomer):
    feature: str
    unit: str
    price_cents: int
    expected_cost_micros: int
    target_margin_bps: int
    currency: str


class Quote(TypedDict):
    id: str
    expires_at: str
    mode: str
    price: QuotedPrice
    x402: dict[str, Any]
    payment_required: str
    mpp: dict[str, Any]
    www_authenticate: str


class PaidRequest(TypedDict):
    quote_id: str
    payment_reference: str
    amount_cents: int
    currency: str


class PaidReceipt(TypedDict):
    quote_id: str
    payment_reference: str
    recorded_at: int
    mode: str
    price: QuotedPrice


class PaymentApiError(Exception):
    """The sandbox payment API refused the request."""

    def __init__(self, status: int) -> None:
        super().__init__(f"pricelab answered HTTP {status}")
        self.status = status
