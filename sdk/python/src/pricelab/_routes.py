"""Where the sdk talks to pricelab: the only place a url path is written down.
AUDR and the guard use the original routes until the server versions them."""

from __future__ import annotations

ROUTES = {
    # POST: one AUDR record, a JSON array, or NDJSON
    "records": "/api/audr",
    # POST {customer, model}: allow, downgrade or cap
    "check": "/api/harness/check",
    "contracts": "/v1/contracts",
    "what_if": "/v1/whatif",
    "quote": "/v1/quotes",
    "paid": "/v1/paid-requests",
}


def endpoint(base: str, route: str) -> str:
    """the full url of a route under the base url the app configured"""
    return f"{base.rstrip('/')}{ROUTES[route]}"
