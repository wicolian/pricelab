# licensing

pricelab is open core. The pricing core and the SDKs are open source under the
[Apache License 2.0](server/core/LICENSE-APACHE). The server, the connectors,
autopilot and signals stay under the [pricelab License](LICENSE).

Copyright (c) 2026 Koushik Venkatesan (GitHub: wicolian).

## open: Apache-2.0

Use, change and ship these in anything, paid or free. Each one has a
`LICENSE-APACHE` file next to its manifest and declares Apache-2.0 in that
manifest. The `server/core` source files also start with
`SPDX-License-Identifier: Apache-2.0`.

| path | what | package |
|---|---|---|
| `server/core` | pricing math and types, no io | crate `pricelab-core` |
| `server/pricing` | pricing engine: units, price shapes, contracts | crate `pricelab-pricing` |
| `sdk/rust/pricelab-sdk` | Rust SDK | crate `pricelab` |
| `sdk/rust/pricelab-402` | HTTP 402 middleware | crate `pricelab-402` |
| `sdk/typescript` | TypeScript SDK | npm `pricelab` |
| `sdk/python` | Python SDK | PyPI `pricelab` |

None of these is published yet.

## closed: pricelab License

Everything else in this repository, including:

- `server/app`: the server binary, http api, database, mcp and cli
- `server/connect`: the Stripe, Metronome and AI provider readers, and the
  licence check for live data
- autopilot and signals
- `web`, `deploy`, `npm` and the rest of the repository

Free for Stripe sandboxes and test mode, for evaluation, for companies under
$100k revenue and for personal use. Production use on live Stripe data needs a
paid licence. See [LICENSE](LICENSE).

## older versions

Version 0.2.0 and earlier, and the commits before the pricelab License was
added, stay under the [MIT License](LICENSE-MIT) they were released with.

## contributions

A contribution to an open path is under Apache-2.0, as section 5 of that
licence says. A contribution to a closed path is under section 6 of the
pricelab License.
