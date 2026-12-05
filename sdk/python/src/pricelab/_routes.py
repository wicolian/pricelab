"""Where the sdk talks to pricelab: the only place a url path is written down.
To point the sdk at another api (for example a versioned /v1), change this file."""

from __future__ import annotations

ROUTES = {
    # POST: one AUDR record, a JSON array, or NDJSON
    "records": "/api/audr",
    # POST {customer, model}: allow, downgrade or cap
    "check": "/api/harness/check",
}


def endpoint(base: str, route: str) -> str:
    """the full url of a route under the base url the app configured"""
    return f"{base.rstrip('/')}{ROUTES[route]}"
