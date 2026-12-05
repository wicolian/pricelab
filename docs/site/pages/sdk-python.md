---
title: Python SDK
description: The planned pricelab package for Python, and what to use today.
order: 61
section: SDKs and embed
---
# Python SDK <span class="soon">coming</span>

`pricelab` for Python (planned name, `uv add pricelab` after publish) will be bindings over the Rust pricing core with PyO3, the same shape as the TypeScript SDK, and no pricing math of its own. It is not built yet, so this page has no SDK samples.

## Use today

Call the API with the standard library. This sample needs nothing installed:

```python run=local expect="Gross margin"
import json, os, urllib.request

url = os.environ.get("PRICELAB_URL", "http://localhost:8080")
req = urllib.request.Request(f"{url}/v1/margin", headers={"authorization": f"Bearer {os.environ['PRICELAB_API_KEY']}"})
try:
    with urllib.request.urlopen(req) as res:
        m = json.load(res)
except urllib.error.HTTPError as e:
    err = json.load(e)["error"]
    raise SystemExit(f"{err['code']}: {err['message']}")

print(f"Gross margin {m['gross_margin_pct']:.1f}%: billed ${m['billed_cents'] / 100:,.2f}, AI cost ${m['ai_cost_cents'] / 100:,.2f}, {m['meta']['window']}.")
```

To send AI cost from Python today, post AUDR records to `POST /api/audr`: the fields are in [AI cost and the guard](audr.html#every-field-pricelab-receives).
