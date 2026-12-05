"""AUDR (https://openaudr.dev, spec 1.1.0) records: ids and the readers that turn a
provider response into usage counters. Only numbers and ids are read from a
response, never a prompt, a message or a completion."""

from __future__ import annotations

import os
import time
import uuid
from collections.abc import Mapping
from typing import Any

SPEC_VERSION = "1.1.0"

# the longest ids and costs the server takes (server/src/audr.rs); a record over
# them would get its whole batch refused
LIMIT_ID = 64
LIMIT_ACCOUNT = 200
LIMIT_MODEL = 200
LIMIT_MAX_COST_USD = 100.0


def uuid7(now_ms: int | None = None) -> str:
    """UUIDv7: a time-ordered id the AUDR spec accepts for record_id and run_id."""
    ms = int(time.time() * 1000) if now_ms is None else now_ms
    b = bytearray(os.urandom(16))
    for i in range(6):
        b[i] = (ms >> (8 * (5 - i))) & 0xFF
    b[6] = (b[6] & 0x0F) | 0x70
    b[8] = (b[8] & 0x3F) | 0x80
    return str(uuid.UUID(bytes=bytes(b)))


def g(obj: Any, key: str) -> Any:
    """read a key from a dict or an attribute from an object (the provider clients return models)"""
    if obj is None:
        return None
    if isinstance(obj, Mapping):
        return obj.get(key)
    return getattr(obj, key, None)


def _n(v: Any) -> int | None:
    """a token count: a whole number, 0 or more"""
    if isinstance(v, bool) or not isinstance(v, (int, float)):
        return None
    if v != v or v < 0 or v == float("inf"):
        return None
    return int(v)


def _sub(a: int | None, b: int | None) -> int | None:
    return None if a is None else max(0, a - (b or 0))


def _clean(d: dict[str, Any]) -> dict[str, Any]:
    return {k: v for k, v in d.items() if v is not None}


def usage_of(res: Any) -> dict[str, int] | None:
    """usage counters from an OpenAI or Anthropic response, as AUDR usage.llm.

    Cached tokens are split out of the input, and reasoning tokens out of the
    output, so each token is counted once."""
    u = g(res, "usage")
    if u is None:
        return None
    # Anthropic: input_tokens already leaves out the cache
    if g(u, "cache_read_input_tokens") is not None or g(u, "cache_creation_input_tokens") is not None or g(res, "type") == "message":
        return _clean(
            {
                "input_tokens": _n(g(u, "input_tokens")),
                "cache_read_tokens": _n(g(u, "cache_read_input_tokens")),
                "cache_write_tokens": _n(g(u, "cache_creation_input_tokens")),
                "output_tokens": _n(g(u, "output_tokens")),
                "requests": 1,
            }
        )
    # OpenAI responses: input_tokens counts cached tokens, output counts reasoning
    if _n(g(u, "input_tokens")) is not None:
        cached = _n(g(g(u, "input_tokens_details"), "cached_tokens"))
        reasoning = _n(g(g(u, "output_tokens_details"), "reasoning_tokens"))
        return _clean(
            {
                "input_tokens": _sub(_n(g(u, "input_tokens")), cached),
                "cache_read_tokens": cached,
                "output_tokens": _sub(_n(g(u, "output_tokens")), reasoning),
                "reasoning_tokens": reasoning,
                "requests": 1,
            }
        )
    # OpenAI chat completions and embeddings
    if _n(g(u, "prompt_tokens")) is not None:
        cached = _n(g(g(u, "prompt_tokens_details"), "cached_tokens"))
        reasoning = _n(g(g(u, "completion_tokens_details"), "reasoning_tokens"))
        return _clean(
            {
                "input_tokens": _sub(_n(g(u, "prompt_tokens")), cached),
                "cache_read_tokens": cached,
                "output_tokens": _sub(_n(g(u, "completion_tokens")), reasoning),
                "reasoning_tokens": reasoning,
                "requests": 1,
            }
        )
    return None


def reported_cost_of(res: Any) -> float | None:
    """a cost the provider reported itself (OpenRouter puts it in usage.cost)"""
    c = g(g(res, "usage"), "cost")
    if isinstance(c, str):
        try:
            c = float(c)
        except ValueError:
            return None
    if isinstance(c, bool) or not isinstance(c, (int, float)) or c != c or c < 0:
        return None
    return float(c)


def provider_slug(p: str | None) -> str:
    s = (p or "unknown").split(".")[0].lower()
    s = "".join(ch if ch.isalnum() and ch.isascii() or ch == "-" else "-" for ch in s)
    return s or "unknown"
