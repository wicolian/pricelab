"""The pricelab client: queue AUDR records and send them in the background, ask
the guard before a call, and keep every failure away from the app.

The one rule: pricelab being down, slow or misconfigured never breaks a call.
"""

from __future__ import annotations

import asyncio
import atexit
import contextvars
import json
import logging
import os
import socket
import threading
import time
import urllib.error
import urllib.request
from collections.abc import Callable, Iterator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass, field
from types import TracebackType
from typing import Any, Literal, TypedDict, cast

from ._payments import PaidReceipt, PaidRequest, PaymentApiError, Quote, QuoteRequest
from ._routes import endpoint
from ._audr import (
    LIMIT_ACCOUNT,
    LIMIT_ID,
    LIMIT_MAX_COST_USD,
    LIMIT_MODEL,
    SPEC_VERSION,
    provider_slug,
    reported_cost_of,
    usage_of,
    uuid7,
)

from .offline import _load_native

SDK_NAME = "pricelab"
SDK_VERSION = "0.1.0"

Outcome = Literal["resolved", "escalated", "abandoned", "failed"]
Environment = Literal["production", "staging", "development", "test", "evaluation"]
RunType = Literal["agent_run", "workflow", "single_call"]

_log = logging.getLogger("pricelab")


class CapError(Exception):
    """raised when pricelab caps a customer and the workspace turned that rule on"""

    def __init__(self, customer: str, model: str, reason: str) -> None:
        super().__init__(reason)
        self.customer = customer
        self.model = model


class CheckResult(TypedDict, total=False):
    decision: Literal["allow", "downgrade", "cap"]
    model: str
    losing: bool
    reason: str
    tasks: dict[str, int]
    failed_open: bool


@dataclass
class _Ctx:
    customer: str | None = None
    feature: str | None = None
    run: Run | None = None


_ctx: contextvars.ContextVar[_Ctx | None] = contextvars.ContextVar("pricelab_ctx", default=None)


class Run:
    """one task for one customer: many calls, one outcome. Client counts a resolved run as a resolved task."""

    def __init__(
        self,
        client: Client,
        customer: str,
        *,
        feature: str | None = None,
        name: str | None = None,
        run_id: str | None = None,
        run_type: RunType = "agent_run",
    ) -> None:
        self._client = client
        self.customer = customer
        self.feature = feature
        self.name = name
        self.run_type: RunType = run_type
        # an id the server would refuse (too short or long) would sink its whole batch
        self._shared = bool(run_id and 8 <= len(run_id) <= LIMIT_ID)
        self.run_id = run_id if run_id and self._shared else uuid7()
        self._span = 0
        self._closed = False
        self._token: contextvars.Token[_Ctx | None] | None = None

    def next_span(self) -> str:
        self._span += 1
        # the caller chose the run id, so another run may share it: spans then get a random tail, or two calls would merge into one
        return f"model-call-{self._span}-{uuid7()[-8:]}" if self._shared else f"model-call-{self._span}"

    def end(self, outcome: Outcome, *, code: str | None = None, reason: str | None = None) -> None:
        if self._closed:
            return
        self._closed = True
        self._client._record_outcome(self, outcome, code, reason)

    def resolve(self) -> None:
        self.end("resolved")

    def escalate(self) -> None:
        self.end("escalated")

    def abandon(self) -> None:
        self.end("abandoned")

    def fail(self, code: str = "error", reason: str | None = None) -> None:
        self.end("failed", code=code, reason=reason)

    def __enter__(self) -> Run:
        self._token = _ctx.set(_Ctx(self.customer, self.feature, self))
        return self

    def __exit__(self, et: type[BaseException] | None, e: BaseException | None, tb: TracebackType | None) -> None:
        if self._token is not None:
            _ctx.reset(self._token)
            self._token = None
        if e is not None:
            self.fail(type(e).__name__)


def _category(e: BaseException) -> str:
    """a fixed word for an error: logs never carry the text of an exception or a response, which can hold request content"""
    return "timeout" if isinstance(e, (TimeoutError, socket.timeout)) or isinstance(getattr(e, "reason", None), (TimeoutError, socket.timeout)) else "network error"


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req: Any, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> None:
        return None


def _env(name: str) -> str | None:
    v = os.environ.get(name)
    return v if v else None


def _add(a: dict[str, Any], b: dict[str, Any]) -> dict[str, Any]:
    return {
        "stored": a.get("stored", 0) + b.get("stored", 0),
        "duplicates": a.get("duplicates", 0) + b.get("duplicates", 0),
        "unpriced": a.get("unpriced", 0) + b.get("unpriced", 0),
        "ignored": [*a.get("ignored", []), *b.get("ignored", [])],
        "tasks": {
            "resolved": max(a.get("tasks", {}).get("resolved", 0), b.get("tasks", {}).get("resolved", 0)),
            "total": max(a.get("tasks", {}).get("total", 0), b.get("tasks", {}).get("total", 0)),
        },
    }


@dataclass
class _Options:
    url: str | None
    key: str | None
    environment: str
    name: str
    version: str
    feature: str | None
    check: bool
    check_timeout: float
    check_cache: float
    batch_size: int
    flush_interval: float
    max_queue: int
    send_timeout: float
    retries: int
    retry_base: float
    price: Callable[[str, dict[str, int]], float | None] | None
    warn: Callable[[str], None] | None
    opener: Callable[..., Any]
    no_redirect_opener: Callable[..., Any]
    _warned: dict[str, float] = field(default_factory=dict)


class Client:
    """report AI cost per Stripe customer and ask the guard. Sync; AsyncClient has the async twins."""

    def __init__(
        self,
        url: str | None = None,
        *,
        api_key: str | None = None,
        environment: Environment | None = None,
        name: str = SDK_NAME,
        version: str = SDK_VERSION,
        feature: str | None = None,
        check: bool | None = None,
        check_timeout: float = 0.15,
        check_cache: float = 30.0,
        batch_size: int = 50,
        flush_interval: float = 2.0,
        max_queue: int = 10_000,
        send_timeout: float = 5.0,
        retries: int = 2,
        retry_base: float = 0.2,
        price: Callable[[str, dict[str, int]], float | None] | None = None,
        warn: Callable[[str], None] | None = None,
        opener: Callable[..., Any] | None = None,
    ) -> None:
        """url: the pricelab base url (default PRICELAB_URL). Without one the sdk does nothing and says so once.
        api_key: a workspace api key (pl_live_..., pl_test_...) or the server's PRICELAB_INGEST_TOKEN, sent as a bearer token
        (default PRICELAB_API_KEY, then PRICELAB_INGEST_TOKEN). check: ask before each call (PRICELAB_CHECK=1)."""
        u = (url or _env("PRICELAB_URL") or "").strip().rstrip("/")
        key = api_key or _env("PRICELAB_API_KEY") or _env("PRICELAB_INGEST_TOKEN")
        env = environment or _env("PRICELAB_ENV") or ("test" if key and key.startswith("pl_test_") else "production")
        self._o = _Options(
            url=u or None,
            key=key,
            environment=env,
            name=name,
            version=version,
            feature=feature,
            check=check if check is not None else (_env("PRICELAB_CHECK") in ("1", "true")),
            check_timeout=check_timeout,
            check_cache=check_cache,
            batch_size=batch_size,
            flush_interval=flush_interval,
            max_queue=max_queue,
            send_timeout=send_timeout,
            retries=retries,
            retry_base=retry_base,
            price=price,
            warn=warn,
            opener=opener or urllib.request.urlopen,
            no_redirect_opener=opener or urllib.request.build_opener(_NoRedirect()).open,
        )
        self._queue: list[dict[str, Any]] = []
        self._lock = threading.Lock()
        self._send_lock = threading.Lock()
        self._wake = threading.Event()
        self._thread: threading.Thread | None = None
        self._answers: dict[tuple[str, str], tuple[float, CheckResult]] = {}
        self.url = self._o.url
        self.environment = env
        self.enabled = self.url is not None
        if not self.enabled:
            self._warn("url", "PRICELAB_URL is not set and no url was given: nothing is reported and every call goes ahead")

    # ---- plumbing ----

    def _warn(self, kind: str, message: str) -> None:
        """the same warning goes out at most once a minute, so a down pricelab does not flood a log; a different reason is a new warning"""
        now = time.monotonic()
        key = f"{kind}|{message}"
        last = self._o._warned.get(key)
        if last is not None and now - last < 60:
            return
        if len(self._o._warned) > 200:
            self._o._warned.pop(next(iter(self._o._warned)), None)
        self._o._warned[key] = now
        try:
            (self._o.warn or _log.warning)(f"pricelab: {message}")
        except Exception:
            pass  # a broken logger must not break the app either

    def _request(
        self, route: str, body: bytes, content_type: str, timeout: float, *, key: str | None = None
    ) -> tuple[int, bytes]:
        # urllib's own user agent is refused by some firewalls (the live demo answers 403 to it)
        headers = {"content-type": content_type, "user-agent": f"{SDK_NAME}-python/{SDK_VERSION}"}
        if key is not None:
            headers["idempotency-key"] = key
        req = urllib.request.Request(endpoint(self.url or "", route), data=body, headers=headers, method="POST")
        if self._o.key:
            req.add_unredirected_header("Authorization", f"Bearer {self._o.key}")
        opener = self._o.no_redirect_opener if self._o.key or key is not None else self._o.opener
        try:
            with opener(req, timeout=timeout) as res:
                return int(res.status), bytes(res.read())
        except urllib.error.HTTPError as e:
            try:
                return int(e.code), e.read()
            finally:
                e.close()

    # ---- who is calling ----

    def run(self, customer: str, *, feature: str | None = None, name: str | None = None, run_id: str | None = None) -> Run:
        """a run for one customer: one task, many calls, one outcome. Use it as `with pl.run(...) as run:`"""
        return Run(self, customer, feature=feature, name=name, run_id=run_id)

    def current(self) -> Run | None:
        c = _ctx.get()
        return c.run if c else None

    @contextmanager
    def customer(self, customer: str, *, feature: str | None = None) -> Iterator[None]:
        """everything inside the block is charged to this Stripe customer. Works in threads and asyncio"""
        token = _ctx.set(_Ctx(customer, feature, None))
        try:
            yield
        finally:
            _ctx.reset(token)

    def _run_for(self, customer: str | Callable[[], str | None] | None, feature: str | None) -> Run | None:
        """the run to charge a wrapped call to: the current run, else one call on its own. None when no customer is known"""
        c = _ctx.get()
        who: str | None
        try:
            who = customer() if callable(customer) else customer
        except Exception:
            who = None
        if c and c.run and (who is None or c.run.customer == who):
            return c.run
        who = who or (c.customer if c else None)
        if not who:
            self._warn("customer", "a call with no customer was not reported: use pricelab.customer(), a run or the customer argument")
            return None
        return Run(self, who, feature=feature or (c.feature if c else None), run_type="single_call")

    def price_contract(self, request: Mapping[str, object]) -> dict[str, Any]:
        """Price an inline contract locally when available, otherwise through the API."""
        native = _load_native()
        if native is not None:
            return cast(dict[str, Any], json.loads(native.price_contract(json.dumps(dict(request)))))
        return cast(dict[str, Any], self._pricing_post("contracts", request)["statement"])

    def customer_margin(self, request: Mapping[str, object]) -> dict[str, Any]:
        """Calculate margin from caller-provided usage and cost in the price book's currency."""
        native = _load_native()
        if native is not None:
            return cast(dict[str, Any], json.loads(native.customer_margin(json.dumps(dict(request)))))
        current = self._pricing_post("what_if", {
            "current": request["contract"],
            "proposed": request["contract"],
            "period": request["period"],
            "cost_cents": request["cost_cents"],
        })["current"]
        return {field: current[field] for field in ("revenue_cents", "cost_cents", "margin_pct", "statement")}

    def _pricing_post(self, route: str, request: Mapping[str, object]) -> dict[str, Any]:
        if not self.enabled:
            raise ValueError("PRICELAB_URL is not set")
        status, raw = self._request(route, json.dumps(dict(request)).encode(), "application/json", self._o.send_timeout)
        if not 200 <= status < 300:
            raise ValueError(f"pricelab answered HTTP {status}")
        return cast(dict[str, Any], json.loads(raw))

    def quote(self, request: QuoteRequest, key: str) -> Quote:
        """Issue a sandbox quote. Reuse the same idempotency key when retrying."""
        return cast(Quote, self._payment_post("quote", request, key))

    def record_paid(self, request: PaidRequest, key: str) -> PaidReceipt:
        """Record a simulated receipt. Reuse the same reference and key when retrying."""
        return cast(PaidReceipt, self._payment_post("paid", request, key))

    def _payment_post(self, route: str, request: Mapping[str, object], key: str) -> dict[str, Any]:
        if not self.enabled:
            raise ValueError("PRICELAB_URL is not set")
        status, raw = self._request(
            route, json.dumps(dict(request)).encode(), "application/json", self._o.send_timeout, key=key
        )
        if not 200 <= status < 300:
            raise PaymentApiError(status)
        value = json.loads(raw)
        if not isinstance(value, dict):
            raise ValueError("pricelab returned an invalid payment response")
        return value

    # ---- the guard ----

    @property
    def guarding(self) -> bool:
        return self._o.check and self.enabled

    def check(self, customer: str, model: str) -> CheckResult:
        """ask pricelab what to do. Any error or a slow answer means allow"""
        return self._check_sync(customer, model)

    def _check_sync(self, customer: str, model: str) -> CheckResult:

        def open_(why: str) -> CheckResult:
            return {"decision": "allow", "model": model, "losing": False, "reason": why, "failed_open": True}

        if not self.enabled:
            return open_("pricelab is not configured")
        key = (customer, model)
        hit = self._answers.get(key)
        if hit and time.monotonic() - hit[0] < self._o.check_cache:
            return hit[1]
        try:
            status, raw = self._request(
                "check", json.dumps({"customer": customer, "model": model}).encode(), "application/json", self._o.check_timeout
            )
            if not 200 <= status < 300:
                return open_(f"pricelab answered {status}")
            d = json.loads(raw)
            if not isinstance(d, dict) or d.get("decision") not in ("allow", "downgrade", "cap") or not isinstance(d.get("model"), str) or not d["model"]:
                return open_("pricelab sent an answer the sdk does not know")
            if len(self._answers) > 1000:
                self._answers.pop(next(iter(self._answers)), None)
            self._answers[key] = (time.monotonic(), d)  # type: ignore[assignment]
            return d  # type: ignore[return-value]
        except Exception as e:
            return open_(f"no answer from pricelab ({_category(e)})")

    def decide(self, customer: str, model: str) -> str:
        """the model to call. Raises CapError only on a cap"""
        return self._decide_sync(customer, model)

    def _decide_sync(self, customer: str, model: str) -> str:
        if not self.guarding:
            return model
        return self._apply(customer, model, self._check_sync(customer, model))

    def _decide_now(self, customer: str, model: str) -> str:
        """the model to call from the last answer for this customer and model, for code that cannot wait.
        With no answer yet the call goes ahead and one is fetched in the background for next time. Raises CapError only on a cap"""
        if not self.guarding:
            return model
        hit = self._answers.get((customer, model))
        if hit is None or time.monotonic() - hit[0] >= self._o.check_cache:
            threading.Thread(target=lambda: self._apply_quiet(customer, model), daemon=True).start()
            return model
        return self._apply(customer, model, hit[1])

    def _apply_quiet(self, customer: str, model: str) -> None:
        d = self._check_sync(customer, model)
        if d.get("failed_open"):
            self._warn("check", f"check skipped, calling {model}: {d.get('reason')}")

    async def _adecide(self, customer: str, model: str) -> str:
        """decide for async code: the check runs in a thread, so it never blocks the event loop"""
        if not self.guarding:
            return model
        return self._apply(customer, model, await asyncio.to_thread(self._check_sync, customer, model))

    def _apply(self, customer: str, model: str, d: CheckResult) -> str:
        if d.get("failed_open"):
            self._warn("check", f"check skipped, calling {model}: {d.get('reason')}")
        if d.get("decision") == "cap":
            raise CapError(customer, model, str(d.get("reason", "capped")))
        return d["model"] if d.get("decision") == "downgrade" else model

    # ---- reporting ----

    def record(self, rec: dict[str, Any]) -> None:
        """queue one AUDR record. Never raises"""
        if not self.enabled:
            return
        try:
            with self._lock:
                self._queue.append(rec)
                over = len(self._queue) - self._o.max_queue
                if over > 0:
                    del self._queue[:over]
                full = len(self._queue) >= self._o.batch_size
            if over > 0:
                self._warn("queue", f"dropped {over} old records: pricelab is not taking them")
            self._ensure_thread()
            if full:
                self._wake.set()
        except Exception as e:
            self._warn("queue", "could not queue a record")

    def _ensure_thread(self) -> None:
        if self._thread is None or not self._thread.is_alive():
            with self._lock:
                if self._thread is None or not self._thread.is_alive():
                    self._thread = threading.Thread(target=self._loop, name="pricelab-flush", daemon=True)
                    self._thread.start()
                    atexit.register(self._flush_sync)

    def _loop(self) -> None:
        while True:
            self._wake.wait(self._o.flush_interval)
            self._wake.clear()
            self._flush_sync()

    def flush(self) -> None:
        """send what is queued now. Returns when sent or dropped; never raises. In a serverless handler call it before returning"""
        self._flush_sync()

    def _flush_sync(self) -> None:
        if not self.enabled:
            return
        with self._send_lock:
            while True:
                with self._lock:
                    batch = self._queue[: self._o.batch_size]
                    del self._queue[: self._o.batch_size]
                if not batch:
                    return
                self._post(batch)

    def send_records(self, records: list[dict[str, Any]]) -> dict[str, Any] | None:
        """send these records now, in one go, without the queue. Returns what pricelab stored, or None if they were dropped. Never raises"""
        return self._send_records_sync(records)

    def _send_records_sync(self, records: list[dict[str, Any]]) -> dict[str, Any] | None:
        if not self.enabled or not records:
            return None
        total: dict[str, Any] | None = None
        with self._send_lock:
            for i in range(0, len(records), 5000):
                r = self._post(records[i : i + 5000])
                if r is not None:
                    total = r if total is None else _add(total, r)
        return total

    def _post(self, batch: list[dict[str, Any]]) -> dict[str, Any] | None:
        """POST one batch. A 429, a 5xx or no answer is tried again; a 400 or 422 on many records is split, so one bad record cannot sink the rest"""
        why = "send failed"
        body = "\n".join(json.dumps(r) for r in batch).encode()
        for attempt in range(self._o.retries + 1):
            if attempt:
                time.sleep(self._o.retry_base * 4 ** (attempt - 1))
            try:
                status, raw = self._request("records", body, "application/x-ndjson", self._o.send_timeout)
                if 200 <= status < 300:
                    try:
                        out = json.loads(raw)
                    except ValueError:
                        return None
                    return out if isinstance(out, dict) else None
                why = f"pricelab answered {status}"
                if status in (400, 422) and len(batch) > 1:
                    mid = (len(batch) + 1) // 2
                    a, b = self._post(batch[:mid]), self._post(batch[mid:])
                    return _add(a, b) if a is not None and b is not None else (a if a is not None else b)
                if status != 429 and status < 500:
                    break
            except Exception as e:
                why = _category(e)
        self._warn("send", f"dropped {len(batch)} records: {why}")
        return None

    def report_cost(
        self,
        customer: str,
        model: str,
        *,
        provider: str | None = None,
        usage: dict[str, int] | None = None,
        cost: float | None = None,
        feature: str | None = None,
        operation: Literal["generation", "embedding"] = "generation",
        duration_ms: float = 0,
        run_id: str | None = None,
    ) -> None:
        """report one AI call no wrapper saw: the customer, the model and the usage or the cost (USD). Never raises"""
        try:
            run = Run(self, customer, feature=feature, run_type="single_call", run_id=run_id)
            self._record_usage(run, model, provider, operation, dict(usage or {"requests": 1}), cost, time.time() - max(0.0, duration_ms) / 1000, feature)
        except Exception as e:
            self._warn("build", "could not build a record (a price() function that raises?)")

    def _base(self, run: Run, span: str, started: float) -> dict[str, Any]:
        now = time.time()
        return {
            "spec_version": SPEC_VERSION,
            "record_id": uuid7(),
            "emitter": {"component": "harness", "name": self._o.name, "version": self._o.version},
            "timing": {
                "event_time": time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(now)) + f".{int(now * 1000) % 1000:03d}Z",
                "duration_ms": max(0, round((now - started) * 1000)),
            },
            "run": {k: v for k, v in {"run_id": run.run_id, "span_id": span, "name": run.name, "run_type": run.run_type}.items() if v is not None},
        }

    def _attribution(self, run: Run, feature: str | None = None) -> dict[str, Any]:
        a = {"environment": self._o.environment, "account_id": run.customer, "feature_id": feature or run.feature or self._o.feature}
        return {k: v for k, v in a.items() if v is not None}

    def _record_call(self, run: Run, model: str, provider: str, operation: str, res: Any, started: float) -> None:
        try:
            self._record_usage(run, model, provider, operation, usage_of(res) or {"requests": 1}, reported_cost_of(res), started, None)
        except Exception as e:
            self._warn("build", "could not build a record (a price() function that raises?)")

    def _record_usage(
        self, run: Run, model: str, provider: str | None, operation: str, usage: dict[str, int], reported: float | None, started: float, feature: str | None
    ) -> None:
        if not run.customer or len(run.customer) > LIMIT_ACCOUNT:
            self._warn("customer", f"a call was not reported: the customer must be 1 to {LIMIT_ACCOUNT} characters")
            return
        cost = reported
        if cost is None and self._o.price is not None:
            cost = self._o.price(model, usage)
        if cost is not None and not (cost == cost and cost >= 0):
            cost = None
        if cost is not None and cost > LIMIT_MAX_COST_USD:
            self._warn("cost", f"a cost of {cost} USD is over what pricelab takes for one call ({LIMIT_MAX_COST_USD:g}); it was sent without a cost")
            cost = None
        rec: dict[str, Any] = {
            **self._base(run, run.next_span(), started),
            "resource": {"provider": provider_slug(provider), "type": "model", "name": (model or "unknown")[:LIMIT_MODEL], "operation": operation, "modality": "text"},
            "attribution": self._attribution(run, feature),
            "usage": {"llm": usage},
        }
        if cost is not None:
            rec["cost"] = {"total_cost": cost, "currency": "USD"}
        self.record(rec)

    def _record_outcome(self, run: Run, outcome: str, code: str | None, reason: str | None) -> None:
        try:
            rec = self._base(run, "run-summary", time.time())
            rec["run"] = {**rec["run"], "outcome": outcome}
            if code:
                rec["run"]["error_code"] = code[:32]
            if reason:
                rec["run"]["error_reason"] = reason[:32]
            rec["resource"] = {"provider": "self-hosted", "type": "tool", "name": "agent_loop", "operation": "tool_execution"}
            rec["attribution"] = self._attribution(run)
            rec["usage"] = {"tool": {"type": "invocation", "call_count": 1}}
            self.record(rec)
        except Exception as e:
            self._warn("build", "could not build an outcome record")

    # ---- wrappers ----

    def wrap(self, client: Any, *, customer: str | Callable[[], str | None] | None = None, feature: str | None = None) -> Any:
        """wrap an OpenAI or Anthropic client (sync or async). The same object comes back, patched, so its type is unchanged"""
        from ._wrap import wrap_client

        return wrap_client(self, client, customer, feature)


class AsyncClient(Client):
    """the same client for asyncio code: check, decide, flush and send_records are coroutines and never block the loop"""

    async def price_contract(self, request: Mapping[str, object]) -> dict[str, Any]:  # type: ignore[override]
        return await asyncio.to_thread(super().price_contract, request)

    async def customer_margin(self, request: Mapping[str, object]) -> dict[str, Any]:  # type: ignore[override]
        return await asyncio.to_thread(super().customer_margin, request)

    async def quote(self, request: QuoteRequest, key: str) -> Quote:  # type: ignore[override]
        return await asyncio.to_thread(super().quote, request, key)

    async def record_paid(self, request: PaidRequest, key: str) -> PaidReceipt:  # type: ignore[override]
        return await asyncio.to_thread(super().record_paid, request, key)

    async def check(self, customer: str, model: str) -> CheckResult:  # type: ignore[override]
        return await asyncio.to_thread(self._check_sync, customer, model)

    async def decide(self, customer: str, model: str) -> str:  # type: ignore[override]
        return await self._adecide(customer, model)

    async def flush(self) -> None:  # type: ignore[override]
        await asyncio.to_thread(self._flush_sync)

    async def send_records(self, records: list[dict[str, Any]]) -> dict[str, Any] | None:  # type: ignore[override]
        return await asyncio.to_thread(self._send_records_sync, records)
