"""Exercise the installed wheel and the existing Python SDK's API fallback."""
import asyncio
import json
import sys
import unittest
from pathlib import Path
from unittest.mock import Mock

from pricelab import AsyncClient, Client, offline

DIR = Path(__file__).parent
CASES = json.loads((DIR / "cases.json").read_text())
GOLDENS = DIR / "../../../server/pricing/tests/golden"
WITH_NATIVE = len(sys.argv) == 2 and sys.argv.pop() == "native"


def request(golden):
    return {
        "contract": golden["contract"],
        "period": {"usage": golden["usage"], "to": golden["billed_through"]},
    }


class GoldenTest(unittest.TestCase):
    def test_the_python_sdk_prices_the_checked_in_contract_fixtures(self):
        goldens = {}
        for path in sorted(GOLDENS.glob("*.json")):
            golden = json.loads(path.read_text())
            goldens[golden["contract"]["id"]] = golden
        self.assertGreaterEqual(len(goldens), 14)

        fixture = goldens[CASES["contract"]]
        contract, usage = fixture["contract"], fixture["usage"]
        expected = CASES["margin"]
        margin = {
            "contract": contract, "period": {"usage": usage, "to": expected["to"]},
            "cost_cents": expected["cost_cents"],
        }

        def respond(req, **kwargs):
            self.assertFalse(WITH_NATIVE, "offline pricing must never send an HTTP request")
            self.assertEqual(req.get_header("Authorization"), "Bearer fixture-credential")
            self.assertEqual(req.method, "POST")
            input_ = json.loads(req.data)
            if req.selector == "/v1/contracts":
                golden = goldens[input_["contract"]["id"]]
                self.assertEqual(input_, request(golden))
                out = {"statement": golden["statement"]}
            else:
                self.assertEqual(req.selector, "/v1/whatif")
                self.assertEqual(input_, {
                    "current": contract, "proposed": contract, "period": margin["period"],
                    "cost_cents": margin["cost_cents"],
                })
                out = {"current": {
                    "revenue_cents": expected["revenue_cents"], "cost_cents": expected["cost_cents"],
                    "margin_pct": expected["margin_pct"],
                    "statement": {**fixture["statement"], "invoices": [fixture["statement"]["invoices"][0]],
                                  "total": expected["revenue_cents"]},
                }}
            response = Mock(status=200)
            response.__enter__ = Mock(return_value=response)
            response.__exit__ = Mock(return_value=False)
            response.read.return_value = json.dumps(out).encode()
            return response

        client = Client("https://fixture.invalid", api_key="fixture-credential", opener=respond)
        for golden in goldens.values():
            self.assertEqual(client.price_contract(request(golden)), golden["statement"], golden["contract"]["id"])

        async_client = AsyncClient("https://fixture.invalid", api_key="fixture-credential", opener=respond)
        result = asyncio.run(async_client.customer_margin(margin))
        self.assertEqual(result["revenue_cents"], expected["revenue_cents"])
        self.assertEqual(result["cost_cents"], expected["cost_cents"])
        self.assertEqual(result["margin_pct"], expected["margin_pct"])
        self.assertEqual(result["statement"]["invoices"][0], fixture["statement"]["invoices"][0])

        if WITH_NATIVE:
            book = CASES["book"]
            priced = offline.price_book(json.dumps({
                "plan": contract["list"], "usage": usage,
                **{k: book[k] for k in ("from", "to", "rounding")},
            }))
            self.assertEqual(json.loads(priced)["total"], book["total"])
            self.assertEqual(json.loads(offline.quote_price(json.dumps(CASES["quote"]["input"]))), CASES["quote"]["output"])
            self.assertEqual(offline.quote_price(CASES["wide_quote"]["input"]), CASES["wide_quote"]["output"])
            audr = CASES["audr"]
            record = audr["record"]
            self.assertEqual(json.loads(offline.validate_audr(json.dumps({"record": record, "now": audr["now"]}))), audr["keep"])
            ignored = {**record, "attribution": {}}
            self.assertEqual(json.loads(offline.validate_audr(json.dumps({"record": ignored, "now": audr["now"]}))), audr["ignore"])
            with self.assertRaisesRegex(ValueError, "invalid request JSON"):
                offline.price_contract("{")
            record["usage"]["llm"].update(input_tokens=2**63 - 1, cache_read_tokens=1)
            with self.assertRaisesRegex(ValueError, "combined token count"):
                offline.validate_audr(json.dumps({"record": record, "now": audr["now"]}))
        else:
            with self.assertRaisesRegex(RuntimeError, "requires the pricelab native wheel"):
                offline.quote_price(json.dumps(CASES["quote"]["input"]))
        print(f"python: {len(goldens)} contracts matched every invoice and line")


if __name__ == "__main__":
    unittest.main()
