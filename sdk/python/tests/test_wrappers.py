"""the OpenAI and Anthropic wrappers on the real client libraries, sync and async,
against a fake provider: the client keeps its type and return values, streams
still stream, and usage is read from the answer (streamed or not)"""

from __future__ import annotations

from typing import Any

import anthropic
import openai
import pytest

from pricelab import CapError, Pricelab

from .conftest import FakePricelab, FakeProvider

MSG = [{"role": "user", "content": "x"}]
ANTHROPIC_USAGE = {"input_tokens": 90, "cache_read_tokens": 10, "cache_write_tokens": 5, "output_tokens": 40, "requests": 1}


@pytest.fixture()
def pl(sink: FakePricelab) -> Pricelab:
    return Pricelab(sink.url, check=True, check_cache=0, retry_base=0.005, warn=lambda m: None)


def oa(provider: FakeProvider) -> openai.OpenAI:
    return openai.OpenAI(api_key="k", base_url=f"{provider.url}/v1", max_retries=0)


def aoa(provider: FakeProvider) -> openai.AsyncOpenAI:
    return openai.AsyncOpenAI(api_key="k", base_url=f"{provider.url}/v1", max_retries=0)


def an(provider: FakeProvider) -> anthropic.Anthropic:
    return anthropic.Anthropic(api_key="k", base_url=provider.url, max_retries=0)


def aan(provider: FakeProvider) -> anthropic.AsyncAnthropic:
    return anthropic.AsyncAnthropic(api_key="k", base_url=provider.url, max_retries=0)


def last(pl: Pricelab, sink: FakePricelab) -> dict[str, Any]:
    pl.flush()
    return sink.records[-1]


def test_the_wrapped_openai_client_is_still_an_openai_client_and_answers_like_the_plain_one(pl: Pricelab, sink: FakePricelab, provider: FakeProvider) -> None:
    client = pl.wrap(oa(provider))
    assert isinstance(client, openai.OpenAI)
    plain = oa(provider).chat.completions.create(model="m1", messages=MSG)  # type: ignore[arg-type]
    with pl.customer("cus_oa"):
        wrapped = client.chat.completions.create(model="m1", messages=MSG)
    assert wrapped.model_dump() == plain.model_dump()
    assert last(pl, sink)["attribution"]["account_id"] == "cus_oa"
    assert callable(client.models.list)  # methods that are not watched pass through
    assert pl.wrap(client) is client  # wrapping twice does not report twice
    with pl.customer("cus_oa"):
        client.chat.completions.create(model="m1", messages=MSG)
    pl.flush()
    assert len(sink.records) == 2  # one record per call, not two


def test_openai_a_streamed_chat_reports_its_usage_after_the_app_has_read_it_and_the_chunks_are_unchanged(pl: Pricelab, sink: FakePricelab, provider: FakeProvider) -> None:
    client = pl.wrap(oa(provider))
    with pl.customer("cus_stream"):
        stream = client.chat.completions.create(model="m1", messages=MSG, stream=True, stream_options={"include_usage": True})
    assert isinstance(stream, openai.Stream)
    chunks = list(stream)
    assert chunks[0].choices[0].delta.content == "hi" and len(chunks) == 2
    r = last(pl, sink)
    assert r["attribution"]["account_id"] == "cus_stream"
    assert r["usage"]["llm"] == {"input_tokens": 100, "cache_read_tokens": 20, "output_tokens": 20, "reasoning_tokens": 10, "requests": 1}


def test_openai_a_stream_the_app_stops_reading_early_is_still_reported_once(pl: Pricelab, sink: FakePricelab, provider: FakeProvider) -> None:
    client = pl.wrap(oa(provider))
    with pl.customer("cus_break"):
        with client.chat.completions.create(model="m1", messages=MSG, stream=True) as stream:
            for _ in stream:
                break
    pl.flush()
    assert len(sink.records) == 1


def test_openai_responses_and_embeddings_report_usage_under_the_right_operation(pl: Pricelab, sink: FakePricelab, provider: FakeProvider) -> None:
    client = pl.wrap(oa(provider))
    with pl.customer("cus_resp"):
        client.responses.create(model="r1", input="x")
    assert last(pl, sink)["usage"]["llm"] == {"input_tokens": 150, "cache_read_tokens": 50, "output_tokens": 50, "reasoning_tokens": 0, "requests": 1}
    with pl.customer("cus_resp"):
        list(client.responses.create(model="r1", input="x", stream=True))
    assert last(pl, sink)["usage"]["llm"]["input_tokens"] == 150
    with pl.customer("cus_emb"):
        client.embeddings.create(model="e1", input="x")
    e = last(pl, sink)
    assert e["resource"]["operation"] == "embedding" and e["usage"]["llm"]["input_tokens"] == 8


def test_openai_an_error_from_the_provider_reaches_the_app_as_it_is_and_nothing_is_reported(pl: Pricelab, sink: FakePricelab, provider: FakeProvider) -> None:
    client = pl.wrap(oa(provider))
    with pl.customer("cus_err"), pytest.raises(openai.InternalServerError):
        client.chat.completions.create(model="boom", messages=MSG)
    pl.flush()
    assert sink.records == []


async def test_openai_async_client_create_stream_and_guard(pl: Pricelab, sink: FakePricelab, provider: FakeProvider) -> None:
    client = pl.wrap(aoa(provider))
    assert isinstance(client, openai.AsyncOpenAI)
    with pl.customer("cus_async"):
        res = await client.chat.completions.create(model="m1", messages=MSG)
    assert res.choices[0].message.content == "the answer"
    assert last(pl, sink)["usage"]["llm"]["input_tokens"] == 100

    with pl.customer("cus_async"):
        stream = await client.chat.completions.create(model="m1", messages=MSG, stream=True, stream_options={"include_usage": True})
        assert isinstance(stream, openai.AsyncStream)
        chunks = [c async for c in stream]
    assert len(chunks) == 2
    assert last(pl, sink)["usage"]["llm"]["output_tokens"] == 20

    sink.check_body = {"decision": "downgrade", "model": "small", "losing": True, "reason": "losing"}
    n = len(provider.models)
    with pl.customer("cus_async"):
        await client.chat.completions.create(model="big", messages=MSG)
    assert provider.models[n:] == ["small"]
    sink.check_body = {"decision": "cap", "model": "", "losing": True, "reason": "over the cap"}
    n = len(provider.models)
    with pl.customer("cus_async"), pytest.raises(CapError):
        await client.chat.completions.create(model="big", messages=MSG)
    assert len(provider.models) == n


def test_anthropic_create_a_raw_stream_and_messages_stream_all_report_usage(pl: Pricelab, sink: FakePricelab, provider: FakeProvider) -> None:
    client = pl.wrap(an(provider))
    assert isinstance(client, anthropic.Anthropic)
    plain = an(provider).messages.create(model="c1", max_tokens=50, messages=MSG)  # type: ignore[arg-type]
    with pl.customer("cus_an"):
        wrapped = client.messages.create(model="c1", max_tokens=50, messages=MSG)  # type: ignore[arg-type]
    assert wrapped.model_dump() == plain.model_dump()
    assert last(pl, sink)["usage"]["llm"] == ANTHROPIC_USAGE

    with pl.customer("cus_an"):
        events = list(client.messages.create(model="c1", max_tokens=50, messages=MSG, stream=True))  # type: ignore[arg-type]
    assert len(events) == 6
    assert last(pl, sink)["usage"]["llm"] == ANTHROPIC_USAGE

    n = len(sink.records)
    with pl.customer("cus_an"):
        with client.messages.stream(model="c1", max_tokens=50, messages=MSG) as s:  # type: ignore[arg-type]
            msg = s.get_final_message()
    assert msg.content[0].type == "text"
    pl.flush()
    assert len(sink.records) - n == 1
    assert sink.records[-1]["usage"]["llm"] == ANTHROPIC_USAGE and sink.records[-1]["resource"]["provider"] == "anthropic"


async def test_anthropic_async_create_and_messages_stream(pl: Pricelab, sink: FakePricelab, provider: FakeProvider) -> None:
    client = pl.wrap(aan(provider))
    assert isinstance(client, anthropic.AsyncAnthropic)
    with pl.customer("cus_aan"):
        await client.messages.create(model="c1", max_tokens=50, messages=MSG)  # type: ignore[arg-type]
    assert last(pl, sink)["usage"]["llm"] == ANTHROPIC_USAGE
    n = len(sink.records)
    with pl.customer("cus_aan"):
        async with client.messages.stream(model="c1", max_tokens=50, messages=MSG) as s:  # type: ignore[arg-type]
            await s.get_final_message()
    pl.flush()
    assert len(sink.records) - n == 1 and sink.records[-1]["usage"]["llm"] == ANTHROPIC_USAGE


def test_anthropic_the_guard_downgrades_create_and_messages_stream_uses_the_last_answer(sink: FakePricelab, provider: FakeProvider) -> None:
    pl = Pricelab(sink.url, check=True, check_cache=60, warn=lambda m: None)
    client = pl.wrap(an(provider))
    sink.check_body = {"decision": "downgrade", "model": "small", "losing": True, "reason": "losing"}
    n = len(provider.models)
    with pl.customer("cus_g"):
        client.messages.create(model="big", max_tokens=50, messages=MSG)  # type: ignore[arg-type]
    assert provider.models[n:] == ["small"]

    # messages.stream returns at once: the first call has no answer yet and goes ahead; the next one is downgraded
    pl2 = Pricelab(sink.url, check=True, check_cache=60, warn=lambda m: None)
    c2 = pl2.wrap(an(provider))
    m = len(provider.models)
    for _ in range(2):
        with pl2.customer("cus_g2"), c2.messages.stream(model="big", max_tokens=50, messages=MSG) as s:  # type: ignore[arg-type]
            s.get_final_message()
        import time

        time.sleep(0.2)
    assert provider.models[m:] == ["big", "small"]
