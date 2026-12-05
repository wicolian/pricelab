"""the contract between the sdk and pricelab, through the real OpenAI client:
what a customer's call reports, what the guard changes, and that nothing
pricelab does can break the call"""

from __future__ import annotations

import threading
import time
from http.server import BaseHTTPRequestHandler

import openai
import pytest

import pricelab
from pricelab import CapError, Client, PaymentApiError

from .conftest import FakeSink, FakeProvider, _Server


def make_client(provider: FakeProvider) -> openai.OpenAI:
    return openai.OpenAI(api_key="sk-test", base_url=f"{provider.url}/v1", max_retries=0)


def ask(client: openai.OpenAI, model: str = "gpt-6-luna", content: str = "hello") -> openai.types.chat.ChatCompletion:
    return client.chat.completions.create(model=model, messages=[{"role": "user", "content": content}])


def test_authenticated_requests_stop_at_a_cross_origin_redirect() -> None:
    origin_requests: list[tuple[str, bool]] = []
    redirected_requests: list[str] = []
    dummy_token = "fixture-bearer"

    class Destination(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            redirected_requests.append(self.path)
            self.send_response(404)
            self.end_headers()

    class Origin(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            origin_requests.append((self.path, self.headers.get("Authorization") == f"Bearer {dummy_token}"))
            self.rfile.read(int(self.headers["Content-Length"]))
            self.send_response(302)
            self.send_header("Location", destination.url + self.path)
            self.end_headers()

    destination = _Server(Destination)
    origin = _Server(Origin)
    try:
        client = Client(origin.url, api_key=dummy_token, check_timeout=2, warn=lambda _: None)
        check = client.check("cus_fixture", "fixture-model")
        assert client.send_records([{"record_id": "fixture"}]) is None
        with pytest.raises(PaymentApiError) as quote_error:
            client.quote({"feature": "app_events", "expected_cost_micros": 1000}, "fixture-quote")
        with pytest.raises(PaymentApiError) as paid_error:
            client.record_paid(
                {"quote_id": "fixture-quote", "payment_reference": "fixture-payment", "amount_cents": 1, "currency": "usd"},
                "fixture-paid",
            )

        assert origin_requests == [
            ("/api/harness/check", True),
            ("/api/audr", True),
            ("/v1/quotes", True),
            ("/v1/paid-requests", True),
        ]
        assert redirected_requests == []
        assert check["failed_open"]
        assert check["reason"] == "pricelab answered 302"
        assert quote_error.value.status == paid_error.value.status == 302
    finally:
        origin.close()
        destination.close()


def test_a_wrapped_call_reports_the_customer_the_usage_and_the_model_the_provider_answered_and_never_the_text(pl: Client, sink: FakeSink, provider: FakeProvider) -> None:
    client = pl.wrap(make_client(provider))
    with pl.customer("cus_report"):
        res = ask(client, "gpt-6-luna", "PROMPT-SECRET-7731")
    assert res.choices[0].message.content == "the answer"
    pl.flush()
    assert len(sink.records) == 1
    r = sink.records[0]
    assert r["attribution"]["account_id"] == "cus_report"
    assert r["attribution"]["environment"] == "production"
    assert r["resource"]["name"] == "gpt-6-luna-2026"  # the model the provider answered with
    assert r["resource"]["provider"] == "openai"
    # 120 prompt tokens with 20 cached, 30 completion tokens with 10 reasoning: counted once each
    assert r["usage"]["llm"] == {"input_tokens": 100, "cache_read_tokens": 20, "output_tokens": 20, "reasoning_tokens": 10, "requests": 1}
    wire = str(sink.records)
    assert "PROMPT-SECRET-7731" not in wire and "the answer" not in wire


def test_the_api_key_goes_as_a_bearer_token_and_a_pl_test_key_reports_as_test(sink: FakeSink, provider: FakeProvider) -> None:
    pl = Client(sink.url, api_key="pl_test_abc")
    with pl.customer("cus_key"):
        ask(pl.wrap(make_client(provider)))
    pl.flush()
    assert sink.auths[0] == "Bearer pl_test_abc"
    assert sink.records[-1]["attribution"]["environment"] == "test"


def test_requests_name_the_sdk_because_urllibs_own_user_agent_is_refused_by_some_firewalls(pl: Client, sink: FakeSink) -> None:
    pl.report_cost("cus_ua", "m", usage={"input_tokens": 1})
    pl.flush()
    assert sink.agents == ["pricelab-python/0.1.0"]


def test_guard_allow_keeps_the_model_downgrade_calls_the_cheaper_one_cap_raises_before_the_provider_is_called(sink: FakeSink, provider: FakeProvider, warnings: list[str]) -> None:
    pl = Client(sink.url, check=True, check_cache=0, warn=warnings.append, retry_base=0.005)
    client = pl.wrap(make_client(provider))

    sink.check_body = {"decision": "allow", "model": "", "losing": True, "reason": "losing"}
    n = len(provider.models)
    with pl.customer("cus_guard"):
        ask(client, "big-model")
    assert provider.models[n:] == ["big-model"]

    sink.check_body = {"decision": "downgrade", "model": "small-model", "losing": True, "reason": "losing"}
    n = len(provider.models)
    with pl.customer("cus_guard"):
        res = ask(client, "big-model")
    assert provider.models[n:] == ["small-model"]
    assert res.model == "small-model-2026"
    pl.flush()
    assert sink.records[-1]["resource"]["name"] == "small-model-2026"  # the cost is booked on the model that ran

    sink.check_body = {"decision": "cap", "model": "", "losing": True, "reason": "over the cap"}
    n = len(provider.models)
    with pl.customer("cus_guard"), pytest.raises(CapError) as e:
        ask(client, "big-model")
    assert e.value.customer == "cus_guard" and str(e.value) == "over the cap"
    assert len(provider.models) == n  # a capped call never reaches the provider
    assert sink.check_asks[-1] == {"customer": "cus_guard", "model": "big-model"}


@pytest.mark.parametrize(
    "status, body",
    [(500, {"decision": "cap"}), (200, "<html>spa</html>"), (200, {"decision": "explode", "model": "x"})],
    ids=["5xx", "not json", "unknown answer"],
)
def test_guard_a_5xx_a_page_that_is_not_json_and_an_answer_it_does_not_know_all_let_the_call_go_ahead(sink: FakeSink, provider: FakeProvider, warnings: list[str], status: int, body: object) -> None:
    pl = Client(sink.url, check=True, check_cache=0, warn=warnings.append)
    sink.check_status, sink.check_body = status, body
    n = len(provider.models)
    with pl.customer("cus_open"):
        res = ask(pl.wrap(make_client(provider)), "big-model")
    assert res.choices[0].message.content == "the answer"
    assert provider.models[n:] == ["big-model"]
    assert len([w for w in warnings if "check skipped" in w]) == 1
    with pl.customer("cus_open"):
        ask(pl.wrap(make_client(provider)), "big-model")
    assert len([w for w in warnings if "check skipped" in w]) == 1  # the same reason is not said again on every call


def test_guard_a_pricelab_that_hangs_costs_the_call_only_the_check_timeout(sink: FakeSink, provider: FakeProvider, warnings: list[str]) -> None:
    sink.check_delay = 3.0
    pl = Client(sink.url, check=True, check_timeout=0.1, warn=warnings.append)
    started = time.monotonic()
    with pl.customer("cus_hang"):
        res = ask(pl.wrap(make_client(provider)))
    assert res.choices[0].message.content == "the answer"
    assert time.monotonic() - started < 1.5
    assert any("check skipped" in w and "timeout" in w for w in warnings), warnings


def test_guard_an_answer_is_reused_for_a_while(sink: FakeSink, provider: FakeProvider) -> None:
    pl = Client(sink.url, check=True, check_cache=60)
    client = pl.wrap(make_client(provider))
    for _ in range(3):
        with pl.customer("cus_cache"):
            ask(client)
    assert len(sink.check_asks) == 1


def test_a_5xx_from_the_sink_is_retried_then_dropped_and_the_call_is_never_affected(sink: FakeSink, provider: FakeProvider, warnings: list[str]) -> None:
    fails = [2]

    def status() -> int:
        fails[0] -= 1
        return 503 if fails[0] >= 0 else 200

    sink.audr_status = status
    pl = Client(sink.url, warn=warnings.append, retry_base=0.005)
    with pl.customer("cus_retry"):
        assert ask(pl.wrap(make_client(provider))).choices[0].message.content == "the answer"
    pl.flush()
    assert sink.posts == 3 and len(sink.records) == 1  # two refusals, then it went through

    sink.audr_status = lambda: 503
    with pl.customer("cus_retry"):
        ask(pl.wrap(make_client(provider)))
    pl.flush()
    assert any("dropped 1 records" in w and "503" in w for w in warnings), warnings


def test_a_sink_that_is_down_drops_the_batch_with_a_warning(provider: FakeProvider, warnings: list[str]) -> None:
    pl = Client("http://127.0.0.1:9", warn=warnings.append, retries=0)
    with pl.customer("cus_down"):
        assert ask(pl.wrap(make_client(provider))).choices[0].message.content == "the answer"
    pl.flush()
    assert any("dropped 1 records" in w for w in warnings), warnings


def test_one_record_the_sink_refuses_does_not_sink_the_good_ones_in_its_batch(pl: Client, sink: FakeSink, warnings: list[str]) -> None:
    good = lambda i: {"spec_version": "1.1.0", "record_id": f"good-record-{i}"}  # noqa: E731
    for rec in (good(1), good(2), {**good(3), "poison": True}, good(4)):
        pl.record(rec)
    pl.flush()
    assert [r["record_id"] for r in sink.records] == ["good-record-1", "good-record-2", "good-record-4"]
    assert any("dropped 1 records" in w for w in warnings)


def test_a_call_with_no_customer_goes_ahead_sends_nothing_and_says_so_once(pl: Client, sink: FakeSink, provider: FakeProvider, warnings: list[str]) -> None:
    client = pl.wrap(make_client(provider))
    ask(client)
    ask(client)
    pl.flush()
    assert sink.records == []  # a production record with no customer would get its whole batch refused
    assert len([w for w in warnings if "no customer" in w]) == 1


def test_with_no_url_the_sdk_does_nothing_and_the_call_still_works(provider: FakeProvider, warnings: list[str], monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("PRICELAB_URL", raising=False)
    pl = Client(check=True, warn=warnings.append, opener=lambda *a, **k: pytest.fail("no request may go out"))
    with pl.customer("cus_x"):
        assert ask(pl.wrap(make_client(provider))).choices[0].message.content == "the answer"
    pl.flush()
    assert pl.enabled is False and len(warnings) == 1


def test_a_record_the_server_would_refuse_is_never_built(pl: Client, sink: FakeSink, warnings: list[str]) -> None:
    run = pl.run("cus_limits", run_id="x" * 100)
    assert run.run_id != "x" * 100 and 8 <= len(run.run_id) <= 64
    pl.report_cost("cus_limits", "m", usage={"input_tokens": 1}, cost=250)
    pl.report_cost("cus_limits", "m", usage={"input_tokens": 1}, cost=0.0042)
    pl.flush()
    huge, fine = sink.records
    assert "cost" not in huge
    assert fine["cost"] == {"total_cost": 0.0042, "currency": "USD"}
    assert any("over what pricelab takes" in w for w in warnings)


def test_report_cost_sends_a_call_no_wrapper_saw_with_the_cost_from_price(sink: FakeSink) -> None:
    pl = Client(sink.url, price=lambda m, u: u.get("input_tokens", 0) * 0.000001)
    pl.report_cost("cus_manual", "my-model", provider="self-hosted", usage={"input_tokens": 2000, "output_tokens": 10}, feature="search")
    pl.flush()
    r = sink.records[-1]
    assert r["attribution"]["feature_id"] == "search"
    assert r["cost"]["total_cost"] == pytest.approx(0.002)
    assert r["run"]["run_type"] == "single_call"


def test_a_run_reports_its_calls_and_its_outcome_under_one_run_id_and_a_raise_marks_it_failed(pl: Client, sink: FakeSink, provider: FakeProvider) -> None:
    client = pl.wrap(make_client(provider))
    with pl.run("cus_run", name="ticket") as run:
        ask(client)
        ask(client)
        run.resolve()
        run.fail()  # already closed: ignored
    with pytest.raises(TypeError), pl.run("cus_run", name="second"):
        raise TypeError("bad input")
    pl.flush()
    first = [r for r in sink.records if r["run"].get("name") == "ticket"]
    assert len({r["run"]["run_id"] for r in first}) == 1
    assert [r["run"]["span_id"] for r in first] == ["model-call-1", "model-call-2", "run-summary"]
    assert first[-1]["run"]["outcome"] == "resolved"
    second = next(r for r in sink.records if r["run"].get("name") == "second")
    assert second["run"]["outcome"] == "failed" and second["run"]["error_code"] == "TypeError"
    assert "bad input" not in str(sink.records)


def test_logs_carry_a_status_and_a_fixed_word_never_the_text_of_a_response_or_an_exception(sink: FakeSink, warnings: list[str]) -> None:
    sink.audr_status = lambda: 503

    def price(model: str, usage: dict[str, int]) -> float:
        raise RuntimeError("SECRET-FROM-PRICE")

    pl = Client(sink.url, warn=warnings.append, retries=0, price=price)
    pl.report_cost("cus_log", "m", usage={"input_tokens": 1})
    pl.record({"spec_version": "1.1.0", "record_id": "record-for-log"})
    pl.flush()
    assert any("dropped 1 records" in w and "503" in w for w in warnings), warnings
    assert len(warnings) >= 2  # the raising price() is reported too
    assert "SECRET" not in "\n".join(warnings)


def test_two_calls_that_share_a_run_id_get_different_span_ids(pl: Client, sink: FakeSink) -> None:
    pl.report_cost("cus_span", "m", usage={"input_tokens": 1}, run_id="shared-run-id-1")
    pl.report_cost("cus_span", "m", usage={"input_tokens": 1}, run_id="shared-run-id-1")
    pl.flush()
    a, b = sink.records
    assert a["run"]["run_id"] == b["run"]["run_id"] and a["run"]["span_id"] != b["run"]["span_id"]


def test_the_background_thread_sends_without_a_flush_call(sink: FakeSink) -> None:
    pl = Client(sink.url, flush_interval=0.05)
    pl.report_cost("cus_bg", "m", usage={"input_tokens": 1})
    deadline = time.monotonic() + 3
    while not sink.records and time.monotonic() < deadline:
        time.sleep(0.01)
    assert len(sink.records) == 1
    assert threading.current_thread().name != "pricelab-flush"


def test_the_default_client_reads_the_environment(sink: FakeSink, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("PRICELAB_URL", sink.url)
    monkeypatch.setenv("PRICELAB_API_KEY", "pl_test_env")
    monkeypatch.setattr(pricelab, "_default", None)
    pricelab.report_cost("cus_env", "m", usage={"input_tokens": 1})
    pricelab.flush()
    assert sink.auths[0] == "Bearer pl_test_env"
    assert sink.records[0]["attribution"]["environment"] == "test"
