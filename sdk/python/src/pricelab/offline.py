"""Offline pricing via the optional native extension. Each function takes and returns JSON text."""

from functools import lru_cache
from importlib import import_module
from typing import Protocol, cast


class _Binding(Protocol):
    def price_contract(self, request: str) -> str: ...
    def price_book(self, request: str) -> str: ...
    def customer_margin(self, request: str) -> str: ...
    def quote_price(self, request: str) -> str: ...
    def validate_audr(self, request: str) -> str: ...


@lru_cache(maxsize=1)
def _load_native() -> _Binding | None:
    try:
        return cast(_Binding, import_module("pricelab._native"))
    except (ImportError, OSError):
        return None


def _binding() -> _Binding:
    native = _load_native()
    if native is None:
        raise RuntimeError("offline pricing requires the pricelab native wheel")
    return native


def price_contract(request: str) -> str:
    """Price an inline contract."""
    return _binding().price_contract(request)


def price_book(request: str) -> str:
    """Price one window through a standalone price book."""
    return _binding().price_book(request)


def customer_margin(request: str) -> str:
    """Calculate a customer's contract margin."""
    return _binding().customer_margin(request)


def quote_price(request: str) -> str:
    """Calculate a unit price with an explicit target margin."""
    return _binding().quote_price(request)


def validate_audr(request: str) -> str:
    """Check one record at the caller's Unix timestamp."""
    return _binding().validate_audr(request)
