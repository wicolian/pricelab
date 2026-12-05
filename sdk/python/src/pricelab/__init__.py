"""pricelab: report what each AI call costs per Stripe customer, and ask pricelab
before a call runs. It never breaks your app: when pricelab is down, slow or
misconfigured the call goes ahead and the sdk says so once.

    import pricelab
    client = pricelab.wrap(OpenAI())              # reads PRICELAB_URL and PRICELAB_API_KEY
    with pricelab.customer("cus_123"):
        client.chat.completions.create(model="gpt-6-luna", messages=messages)
"""

from __future__ import annotations

from collections.abc import Callable
from contextlib import AbstractContextManager
from typing import Any

from ._audr import SPEC_VERSION, provider_slug, reported_cost_of, usage_of, uuid7
from ._client import (
    SDK_NAME,
    SDK_VERSION,
    AsyncClient,
    CapError,
    CheckResult,
    Environment,
    Outcome,
    Client,
    Run,
    RunType,
)

from ._payments import PaidReceipt, PaidRequest, PaymentApiError, Quote, QuotedPrice, QuoteRequest

__version__ = SDK_VERSION
__all__ = [
    "PaidReceipt", "PaidRequest", "PaymentApiError", "Quote", "QuotedPrice", "QuoteRequest",
    "AsyncClient",
    "CapError",
    "CheckResult",
    "Environment",
    "Outcome",
    "Client",
    "Run",
    "RunType",
    "SDK_NAME",
    "SPEC_VERSION",
    "check",
    "customer",
    "default",
    "flush",
    "provider_slug",
    "report_cost",
    "reported_cost_of",
    "run",
    "usage_of",
    "uuid7",
    "wrap",
]

_default: Client | None = None


def default() -> Client:
    """the client the shortcuts below use. Built on first use from PRICELAB_URL, PRICELAB_API_KEY, PRICELAB_ENV and PRICELAB_CHECK"""
    global _default
    if _default is None:
        _default = Client()
    return _default


def wrap(client: Any, *, customer: str | Callable[[], str | None] | None = None, feature: str | None = None) -> Any:
    """wrap an OpenAI or Anthropic client (sync or async). The same object comes back, patched"""
    return default().wrap(client, customer=customer, feature=feature)


def customer(customer: str, *, feature: str | None = None) -> AbstractContextManager[None]:
    """charge everything inside the `with` block to this Stripe customer"""
    return default().customer(customer, feature=feature)


def run(customer: str, *, feature: str | None = None, name: str | None = None, run_id: str | None = None) -> Run:
    """start a run for one customer: one task, many calls, one outcome. Use it as `with pricelab.run(...) as r:`"""
    return default().run(customer, feature=feature, name=name, run_id=run_id)


def check(customer: str, model: str) -> CheckResult:
    """ask pricelab: should this call go ahead for this customer? Any failure means allow"""
    return default().check(customer, model)


def report_cost(customer: str, model: str, **kwargs: Any) -> None:
    """report one AI call no wrapper saw"""
    default().report_cost(customer, model, **kwargs)


def flush() -> None:
    """send what is queued. Call it before a serverless handler returns"""
    default().flush()


