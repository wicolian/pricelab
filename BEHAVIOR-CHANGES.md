# behaviour changes

What a self-hoster or an app calling pricelab sees change, newest first.

## licence (core layer)

- `pricelab-core` (`server/core`) is now open source under Apache-2.0 (owner decision 1, open core): its manifest says `license = "Apache-2.0"`, it ships `server/core/LICENSE-APACHE`, and every source file starts with an SPDX line. The server, the connectors and everything else stay under the pricelab License, which now says it covers the rest of the repository. `LICENSING.md` lists what is open and what is closed. No runtime behaviour changes: the live data licence check sits in `server/connect` and is unchanged.
