"""two fake servers for the tests: a pricelab (records what it is sent, answers the
way server/src/api.rs does) and a model provider (OpenAI and Anthropic shaped
answers, plain and streamed)"""

from __future__ import annotations

import json
import threading
import time
from collections.abc import Callable, Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import pytest

import pricelab


class _Server:
    def __init__(self, handler: type[BaseHTTPRequestHandler]) -> None:
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.server.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


class FakeSink(_Server):
    def __init__(self) -> None:
        self.records: list[dict[str, Any]] = []
        self.auths: list[str | None] = []
        self.agents: list[str | None] = []
        self.posts = 0
        self.audr_status: Callable[[], int] = lambda: 200
        self.check_status = 200
        self.check_body: Any = {"decision": "allow", "model": "", "losing": False, "reason": "ok"}
        self.check_asks: list[dict[str, Any]] = []
        self.check_delay = 0.0
        outer = self

        class H(BaseHTTPRequestHandler):
            def log_message(self, *a: Any) -> None:
                pass

            def do_POST(self) -> None:
                text = self.rfile.read(int(self.headers.get("content-length", 0))).decode()
                outer.auths.append(self.headers.get("authorization"))
                outer.agents.append(self.headers.get("user-agent"))
                if self.path == "/api/harness/check":
                    ask = json.loads(text)
                    outer.check_asks.append(ask)
                    if outer.check_delay:
                        time.sleep(outer.check_delay)
                    b = outer.check_body
                    raw = b if isinstance(b, str) else json.dumps({**b, "model": b.get("model") or ask["model"]})
                    self.send_response(outer.check_status)
                    self.send_header("content-type", "text/html" if isinstance(b, str) else "application/json")
                    self.end_headers()
                    self.wfile.write(raw.encode())
                elif self.path == "/api/audr":
                    outer.posts += 1
                    status = outer.audr_status()
                    recs = [json.loads(line) for line in text.split("\n") if line]
                    if status == 200 and any(r.get("poison") for r in recs):
                        status = 400  # like the real sink: one bad record refuses the whole batch
                    if status != 200:
                        self.send_response(status)
                        self.end_headers()
                        self.wfile.write(b"refused")
                        return
                    outer.records.extend(recs)
                    self.send_response(200)
                    self.send_header("content-type", "application/json")
                    self.end_headers()
                    self.wfile.write(json.dumps({"stored": len(recs), "duplicates": 0, "unpriced": len(recs), "ignored": [], "tasks": {"resolved": 0, "total": 0}}).encode())
                else:
                    self.send_response(404)
                    self.end_headers()

        super().__init__(H)


def _sse(events: list[tuple[str | None, Any]]) -> bytes:
    return "".join((f"event: {e}\n" if e else "") + f"data: {d if isinstance(d, str) else json.dumps(d)}\n\n" for e, d in events).encode()


class FakeProvider(_Server):
    def __init__(self) -> None:
        self.models: list[str] = []
        outer = self

        class H(BaseHTTPRequestHandler):
            def log_message(self, *a: Any) -> None:
                pass

            def _json(self, o: Any, status: int = 200) -> None:
                self.send_response(status)
                self.send_header("content-type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(o).encode())

            def _stream(self, raw: bytes) -> None:
                self.send_response(200)
                self.send_header("content-type", "text/event-stream")
                self.end_headers()
                self.wfile.write(raw)

            def do_POST(self) -> None:
                text = self.rfile.read(int(self.headers.get("content-length", 0))).decode()
                b = json.loads(text) if text else {}
                if b.get("model"):
                    outer.models.append(b["model"])
                m = b.get("model")
                if self.path == "/v1/chat/completions":
                    if m == "boom":
                        return self._json({"error": {"message": "boom"}}, 500)
                    usage = {"prompt_tokens": 120, "completion_tokens": 30, "total_tokens": 150, "prompt_tokens_details": {"cached_tokens": 20}, "completion_tokens_details": {"reasoning_tokens": 10}}
                    if b.get("stream"):
                        chunk = lambda extra: {"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": f"{m}-2026", **extra}  # noqa: E731
                        return self._stream(_sse([(None, chunk({"choices": [{"index": 0, "delta": {"content": "hi"}}]})), (None, chunk({"choices": [], "usage": usage})), (None, "[DONE]")]))
                    return self._json({"id": "c1", "object": "chat.completion", "created": 1, "model": f"{m}-2026", "choices": [{"index": 0, "message": {"role": "assistant", "content": "the answer"}, "finish_reason": "stop"}], "usage": usage})
                if self.path == "/v1/responses":
                    response = {"id": "r1", "object": "response", "created_at": 1, "model": f"{m}-2026", "status": "completed", "output": [], "parallel_tool_calls": True, "tool_choice": "auto", "tools": [], "usage": {"input_tokens": 200, "output_tokens": 50, "total_tokens": 250, "input_tokens_details": {"cached_tokens": 50}, "output_tokens_details": {"reasoning_tokens": 0}}}
                    if b.get("stream"):
                        return self._stream(_sse([("response.completed", {"type": "response.completed", "sequence_number": 1, "response": response})]))
                    return self._json(response)
                if self.path == "/v1/embeddings":
                    return self._json({"object": "list", "model": m, "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2]}], "usage": {"prompt_tokens": 8, "total_tokens": 8}})
                if self.path == "/v1/messages":
                    usage = {"input_tokens": 90, "output_tokens": 40, "cache_read_input_tokens": 10, "cache_creation_input_tokens": 5}
                    message = {"id": "m1", "type": "message", "role": "assistant", "model": f"{m}-2026", "content": [{"type": "text", "text": "the answer"}], "stop_reason": "end_turn", "stop_sequence": None, "usage": usage}
                    if b.get("stream"):
                        return self._stream(
                            _sse(
                                [
                                    ("message_start", {"type": "message_start", "message": {**message, "content": [], "usage": {**usage, "output_tokens": 1}}}),
                                    ("content_block_start", {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                                    ("content_block_delta", {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "the answer"}}),
                                    ("content_block_stop", {"type": "content_block_stop", "index": 0}),
                                    ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None}, "usage": {"output_tokens": 40}}),
                                    ("message_stop", {"type": "message_stop"}),
                                ]
                            )
                        )
                    return self._json(message)
                self.send_response(404)
                self.end_headers()

        super().__init__(H)


@pytest.fixture(scope="session")
def provider() -> Iterator[FakeProvider]:
    p = FakeProvider()
    yield p
    p.close()


@pytest.fixture()
def sink() -> Iterator[FakeSink]:
    s = FakeSink()
    yield s
    s.close()


@pytest.fixture()
def warnings() -> list[str]:
    return []


@pytest.fixture()
def pl(sink: FakeSink, warnings: list[str]) -> Iterator[pricelab.Client]:
    c = pricelab.Client(sink.url, api_key="pl_live_abc", warn=warnings.append, retry_base=0.005, check_cache=0)
    yield c
    c.flush()
