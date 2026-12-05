# site

the pricelab marketing site. static html and css, built by vite. no framework, about 2 kB of js (copy buttons and the
red-pen ring in the hero).

pages: home, product, developers, embed, pricing, security, about, changelog, 404.

## run it

```
cd site
pnpm install
pnpm dev        # http://localhost:5173
pnpm build      # writes dist/, then scripts/check-site.mjs checks every page
pnpm preview    # serves dist/
```

## the numbers are real

every demo number on the site comes from `content/demo.json`. `scripts/capture.mjs` is a plain MCP client: it calls the
live demo's `/mcp/demo` endpoint (initialize, tools/list, tools/call) and `/api/replay`, and writes what came back.
the build fills `{{tokens}}` in the pages from that file and fails if one is missing.

```
pnpm capture                          # the public demo
node scripts/capture.mjs <mcp url>    # any pricelab server
```

re-run it when the demo data changes, then commit `content/demo.json` (not `data/`: the repo ignores every `data/` folder,
where the server keeps its database). the build itself makes no network calls.

## screenshots

`public/shots/*.webp` are real screens of the live demo, cropped to the one part each caption names, so the text stays
readable. each is taken at a 760 px window (desktop columns) and a 390 px window (phones), light and dark:
`python3 scripts/shots.py` (needs agent-browser and pillow) writes the files and their sizes to `content/shots.json`.
`<x-shot name="margin" alt="...">` in a page becomes a `<picture>` that picks the phone crop under 560 px and the dark
file when the reader's system is dark. a name with no size in `content/shots.json` fails the build.

## rules the check enforces

`scripts/check-site.mjs` fails the build when a page has: no title, description or h1 (or more than one h1), an image
with no alt, a template token left unfilled, an em dash, en dash or middle dot, pricelab written with a capital, a
string shaped like a stripe key, or an internal link or `#anchor` that points nowhere.

the rule it cannot check: every claim must be true on the live demo or in the code today, or carry the `coming` mark
(`<span class="soon">coming</span>`).

## how it goes live

nothing deploys it yet. the live demo keeps serving the app at `/`; this site does not touch it.

the plan: put `dist/` on any static host (a cloudflare workers static-assets project, or pages) on its own domain, with
`404.html` as the not-found page. links to the demo are absolute (`https://pricelab.kelashik.workers.dev/margin`,
`/connect`), so the two stay separate. when the site has its own domain, point the demo's "how it works" link at it.
