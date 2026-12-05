"""the sdk against a real pricelab server: what the wrappers send is what
server/src/audr.rs accepts. Runs only when PRICELAB_E2E_URL points at one
(a local `cargo run -- serve` with PRICELAB_INGEST_TOKEN set to PRICELAB_E2E_TOKEN):

    PRICELAB_E2E_URL=http://127.0.0.1:8080 PRICELAB_E2E_TOKEN=... uv run pytest tests/test_e2e.py
"""

from __future__ import annotations

import json
import os
import time
import urllib.request
from typing import Any

import anthropic
import openai
import pytest

from pricelab import Pricelab

from .conftest import FakeProvider

URL = os.environ.get("PRICELAB_E2E_URL")
TOKEN = os.environ.get("PRICELAB_E2E_TOKEN")
pytestmark = pytest.mark.skipif(not URL, reason="set PRICELAB_E2E_URL to run against a real server")


def recording() -> tuple[list[tuple[int, Any]], Any]:
    answers: list[tuple[int, Any]] = []

    class Wrapped:
        def __init__(self, res: Any) -> None:
            self.res = res
            self.status = res.status
            self._body = res.read()

        def read(self) -> bytes:
            return bytes(self._body)

        def __enter__(self) -> Wrapped:
            return self

        def __exit__(self, *a: Any) -> None:
            self.res.close()

    def opener(req: urllib.request.Request, timeout: float) -> Any:
        try:
            res = Wrapped(urllib.request.urlopen(req, timeout=timeout))
        except urllib.error.HTTPError as e:
            if req.full_url.endswith("/api/audr"):
                answers.append((e.code, None))
            raise
        if req.full_url.endswith("/api/audr"):
            answers.append((res.status, json.loads(res.read())))
        return res

    return answers, opener


def test_every_record_a_wrapped_call_a_run_outcome_and_report_cost_send_is_accepted_by_the_real_server(provider: FakeProvider) -> None:
    answers, opener = recording()
    warnings: list[str] = []
    pl = Pricelab(URL, api_key=TOKEN, environment="test", opener=opener, warn=warnings.append)
    gpt = pl.wrap(openai.OpenAI(api_key="k", base_url=f"{provider.url}/v1", max_retries=0))
    claude = pl.wrap(anthropic.Anthropic(api_key="k", base_url=provider.url, max_retries=0))
    customer = f"cus_e2e_py_{int(time.time())}"
    with pl.run(customer, name="e2e") as run:
        gpt.chat.completions.create(model="gpt-6-luna", messages=[{"role": "user", "content": "x"}])
        claude.messages.create(model="claude-sonnet-5-5", max_tokens=10, messages=[{"role": "user", "content": "x"}])
        gpt.embeddings.create(model="text-embedding-4", input="x")
        run.resolve()
    pl.report_cost(customer, "my-model", usage={"input_tokens": 5}, cost=0.001)
    pl.flush()

    assert warnings == []
    assert all(status == 200 for status, _ in answers)
    assert sum(body["stored"] for _, body in answers) == 5  # 3 calls + the outcome + the manual report
    assert [i for _, body in answers for i in body["ignored"]] == []
    guard = pl.check(customer, "gpt-6-luna")
    assert guard["decision"] == "allow" and "failed_open" not in guard  # a real answer, not a fail open


def test_a_wrong_key_is_refused_by_the_server_the_sdk_drops_the_batch_and_the_app_is_not_told() -> None:
    answers, opener = recording()
    warnings: list[str] = []
    pl = Pricelab(URL, api_key="pl_test_wrong", opener=opener, warn=warnings.append, retries=0)
    pl.report_cost("cus_e2e_py_bad", "m", usage={"input_tokens": 1})
    pl.flush()
    assert answers[0][0] == 401
    assert any("dropped 1 records" in w and "401" in w for w in warnings)
