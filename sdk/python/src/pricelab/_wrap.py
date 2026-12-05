"""Wrap an OpenAI or Anthropic client (sync or async).

The same client object comes back with its create and stream methods patched,
so `isinstance` still holds and every other method is untouched. Only the model
name, the stream flag and the response's usage numbers are read: never the
messages, the input or the completion.
"""

from __future__ import annotations

import functools
import time
from collections.abc import Callable
from typing import Any

from ._audr import g
from ._client import CapError, Pricelab, Run

Customer = "str | Callable[[], str | None] | None"
_MARK = "_pricelab_wrapped"


def wrap_client(pl: Pricelab, client: Any, customer: Any, feature: str | None) -> Any:
    if getattr(client, _MARK, False):
        return client
    try:
        if hasattr(client, "messages") and hasattr(client.messages, "create") and not hasattr(client, "chat"):
            _wrap_anthropic(pl, client, customer, feature)
        elif hasattr(client, "chat") or hasattr(client, "responses") or hasattr(client, "embeddings"):
            _wrap_openai(pl, client, customer, feature)
        else:
            pl._warn("wrap", "wrap() did not recognise this client (OpenAI and Anthropic are supported); it is returned as it is")
            return client
        setattr(client, _MARK, True)
    except Exception as e:  # a client we cannot patch is used as it is
        pl._warn("wrap", f"could not wrap the client, it is returned as it is: {e}")
    return client


def _patch(obj: Any, name: str, factory: Callable[[Callable[..., Any]], Callable[..., Any]]) -> None:
    orig = getattr(obj, name, None)
    if orig is None or getattr(orig, "_pricelab", False):
        return
    wrapper = factory(orig)
    wrapper._pricelab = True  # type: ignore[attr-defined]
    setattr(obj, name, wrapper)


def _is_async(client: Any) -> bool:
    return type(client).__name__.startswith("Async")


def _wrap_openai(pl: Pricelab, client: Any, customer: Any, feature: str | None) -> None:
    is_async = _is_async(client)
    for path, operation in (("chat.completions", "generation"), ("responses", "generation"), ("embeddings", "embedding")):
        res: Any = client
        for part in path.split("."):
            res = getattr(res, part, None)
        if res is not None:
            _patch(res, "create", lambda orig, op=operation: _make(pl, orig, "openai", op, customer, feature, _openai_watch, False, is_async))  # type: ignore[misc]


def _wrap_anthropic(pl: Pricelab, client: Any, customer: Any, feature: str | None) -> None:
    is_async = _is_async(client)
    for res in (client.messages, getattr(getattr(client, "beta", None), "messages", None)):
        if res is None:
            continue
        _patch(res, "create", lambda orig: _make(pl, orig, "anthropic", "generation", customer, feature, _anthropic_watch, False, is_async))
        _patch(res, "stream", lambda orig: _make(pl, orig, "anthropic", "generation", customer, feature, _anthropic_manager, True, is_async))


# ---- the wrapper ----


def _make(
    pl: Pricelab,
    orig: Callable[..., Any],
    provider: str,
    operation: str,
    customer: Any,
    feature: str | None,
    watch: Callable[..., Any],
    manager: bool,
    is_async_client: bool,
) -> Callable[..., Any]:
    """`manager` is for anthropic messages.stream: it returns a context manager at once, so the guard can only use the last answer"""
    # the client says whether it is async: a decorated create() is a plain function that returns a coroutine, so looking at it is not enough
    is_async = is_async_client

    def before_sync(kwargs: dict[str, Any]) -> tuple[Run | None, str | None, float]:
        run = pl._run_for(customer, feature)
        asked = kwargs.get("model") if isinstance(kwargs.get("model"), str) else None
        return run, asked, time.time()

    def after(run: Run | None, asked: str | None, use: str | None, kwargs: dict[str, Any], res: Any, started: float) -> Any:
        if run is None:
            return res
        try:
            return watch(pl, run, use or asked or "unknown", provider, operation, kwargs, res, started)
        except Exception:
            return res  # watching must never break the call

    if is_async:

        @functools.wraps(orig)
        async def awrapper(*args: Any, **kwargs: Any) -> Any:
            run, asked, started = before_sync(kwargs)
            use = asked
            if run is not None and asked and pl.guarding:
                use = await pl._adecide(run.customer, asked)  # raises CapError on a cap
                if use != asked:
                    kwargs["model"] = use
            res = await orig(*args, **kwargs)
            return after(run, asked, use, kwargs, res, started)

        if manager:
            # AsyncMessageStreamManager comes back at once (not awaited): a plain function
            @functools.wraps(orig)
            def mwrapper_async(*args: Any, **kwargs: Any) -> Any:
                return _stream_call(pl, orig, args, kwargs, before_sync, after)

            return mwrapper_async
        return awrapper

    @functools.wraps(orig)
    def wrapper(*args: Any, **kwargs: Any) -> Any:
        if manager:
            return _stream_call(pl, orig, args, kwargs, before_sync, after)
        run, asked, started = before_sync(kwargs)
        use = asked
        if run is not None and asked and pl.guarding:
            use = pl._decide_sync(run.customer, asked)  # raises CapError on a cap
            if use != asked:
                kwargs["model"] = use
        res = orig(*args, **kwargs)
        return after(run, asked, use, kwargs, res, started)

    return wrapper


def _stream_call(pl: Pricelab, orig: Callable[..., Any], args: Any, kwargs: dict[str, Any], before: Callable[..., Any], after: Callable[..., Any]) -> Any:
    run, asked, started = before(kwargs)
    use = asked
    if run is not None and asked and pl.guarding:
        use = pl._decide_now(run.customer, asked)  # last answer; raises CapError on a cap
        if use != asked:
            kwargs["model"] = use
    res = orig(*args, **kwargs)
    return after(run, asked, use, kwargs, res, started)


# ---- reading the answer ----


def _once(fn: Callable[..., None]) -> Callable[..., None]:
    done = False

    def inner(*a: Any) -> None:
        nonlocal done
        if done:
            return
        done = True
        try:
            fn(*a)
        except Exception:
            pass

    return inner


def _is_stream(res: Any) -> bool:
    return hasattr(res, "__aiter__") or (hasattr(res, "__iter__") and hasattr(res, "close") and not isinstance(res, (dict, list, str, bytes)))


def _openai_watch(pl: Pricelab, run: Run, model: str, provider: str, operation: str, kwargs: dict[str, Any], res: Any, started: float) -> Any:
    def record(r: Any) -> None:
        pl._record_call(run, g(r, "model") or model, provider, operation, r, started)

    if kwargs.get("stream") and _is_stream(res):
        last: dict[str, Any] = {"model": model}

        def chunk(c: Any) -> None:
            if g(c, "usage") is not None:
                last.update(model=g(c, "model") or last["model"], usage=g(c, "usage"))
            elif g(c, "type") == "response.completed" and g(c, "response") is not None:
                r = g(c, "response")
                last.update(model=g(r, "model") or last["model"], usage=g(r, "usage"))
            elif g(c, "model") and "usage" not in last:
                last["model"] = g(c, "model")

        return _watch(res, chunk, _once(lambda: record(last)))
    record(res)
    return res


def _anthropic_watch(pl: Pricelab, run: Run, model: str, provider: str, operation: str, kwargs: dict[str, Any], res: Any, started: float) -> Any:
    def record(r: Any) -> None:
        pl._record_call(run, g(r, "model") or model, provider, operation, r, started)

    if kwargs.get("stream") and _is_stream(res):
        message: dict[str, Any] = {"type": "message", "model": model, "usage": {}}

        def chunk(e: Any) -> None:
            t = g(e, "type")
            if t == "message_start" and g(e, "message") is not None:
                m = g(e, "message")
                u = g(m, "usage")
                message.update(model=g(m, "model") or model, usage={k: g(u, k) for k in ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens") if g(u, k) is not None})
            elif t == "message_delta" and g(e, "usage") is not None:
                u = g(e, "usage")
                for k in ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"):
                    if isinstance(g(u, k), int):
                        message["usage"][k] = g(u, k)

        return _watch(res, chunk, _once(lambda: record(message)))
    record(res)
    return res


def _anthropic_manager(pl: Pricelab, run: Run, model: str, provider: str, operation: str, kwargs: dict[str, Any], res: Any, started: float) -> Any:
    """messages.stream: read the usage from the stream's own running message when the block ends"""

    def record(stream: Any) -> None:
        snap = stream.current_message_snapshot
        pl._record_call(run, g(snap, "model") or model, provider, operation, snap, started)

    return _watch_manager(res, _once(record))


# ---- patching a stream or a manager in place ----
# The object keeps its identity and stays an instance of its own class: its
# class is swapped for a subclass that tells us about each chunk.

_subclasses: dict[tuple[type, str], type] = {}


def _sub(cls: type, kind: str, build: Callable[[type], dict[str, Any]]) -> type:
    key = (cls, kind)
    if key not in _subclasses:
        _subclasses[key] = type(cls.__name__, (cls,), build(cls))
    return _subclasses[key]


def _watch(stream: Any, on_chunk: Callable[[Any], None], on_end: Callable[[], None]) -> Any:
    def safe(c: Any) -> None:
        try:
            on_chunk(c)
        except Exception:
            pass

    if hasattr(stream, "__aiter__"):

        def build_async(base: type) -> dict[str, Any]:
            async def __aiter__(self: Any) -> Any:
                try:
                    async for item in base.__aiter__(self):  # type: ignore[attr-defined]
                        self._pl_chunk(item)
                        yield item
                finally:
                    self._pl_end()

            async def __anext__(self: Any) -> Any:
                try:
                    item = await base.__anext__(self)  # type: ignore[attr-defined]
                except StopAsyncIteration:
                    self._pl_end()
                    raise
                self._pl_chunk(item)
                return item

            async def close(self: Any) -> None:
                try:
                    await base.close(self)  # type: ignore[attr-defined]
                finally:
                    self._pl_end()

            return {"__aiter__": __aiter__, "__anext__": __anext__, "close": close}

        stream.__class__ = _sub(type(stream), "async", build_async)
    else:

        def build_sync(base: type) -> dict[str, Any]:
            def __iter__(self: Any) -> Any:
                try:
                    for item in base.__iter__(self):  # type: ignore[attr-defined]
                        self._pl_chunk(item)
                        yield item
                finally:
                    self._pl_end()

            def __next__(self: Any) -> Any:
                try:
                    item = base.__next__(self)  # type: ignore[attr-defined]
                except StopIteration:
                    self._pl_end()
                    raise
                self._pl_chunk(item)
                return item

            def close(self: Any) -> None:
                try:
                    base.close(self)  # type: ignore[attr-defined]
                finally:
                    self._pl_end()

            return {"__iter__": __iter__, "__next__": __next__, "close": close}

        stream.__class__ = _sub(type(stream), "sync", build_sync)
    stream._pl_chunk = safe
    stream._pl_end = on_end
    return stream


def _watch_manager(manager: Any, on_end: Callable[[Any], None]) -> Any:
    """anthropic's MessageStreamManager: report when the `with` block ends"""
    if hasattr(manager, "__aenter__"):

        def build_async(base: type) -> dict[str, Any]:
            async def __aenter__(self: Any) -> Any:
                self._pl_stream = await base.__aenter__(self)  # type: ignore[attr-defined]
                return self._pl_stream

            async def __aexit__(self: Any, *exc: Any) -> Any:
                try:
                    return await base.__aexit__(self, *exc)  # type: ignore[attr-defined]
                finally:
                    if exc[0] is None and getattr(self, "_pl_stream", None) is not None:
                        self._pl_end(self._pl_stream)

            return {"__aenter__": __aenter__, "__aexit__": __aexit__}

        manager.__class__ = _sub(type(manager), "amanager", build_async)
    else:

        def build_sync(base: type) -> dict[str, Any]:
            def __enter__(self: Any) -> Any:
                self._pl_stream = base.__enter__(self)  # type: ignore[attr-defined]
                return self._pl_stream

            def __exit__(self: Any, *exc: Any) -> Any:
                try:
                    return base.__exit__(self, *exc)  # type: ignore[attr-defined]
                finally:
                    if exc[0] is None and getattr(self, "_pl_stream", None) is not None:
                        self._pl_end(self._pl_stream)

            return {"__enter__": __enter__, "__exit__": __exit__}

        manager.__class__ = _sub(type(manager), "manager", build_sync)
    manager._pl_end = on_end
    return manager


__all__ = ["wrap_client", "CapError"]
