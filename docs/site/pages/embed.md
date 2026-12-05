---
title: Embed
description: The planned embed components, tokens and theming, for showing a customer their own usage and invoice in your app.
order: 62
section: SDKs and embed
---
# Embed <span class="soon">coming</span>

Embed puts pricelab views inside your own app: a customer sees their own usage, cost and invoice, and asks a question about a line; your admins see margin without a pricelab login. It is not built yet, so this page has no code samples.

## Planned

| part | plan |
|---|---|
| tokens | `POST /v1/embed/tokens` with a key that has the `embed` scope. A token names one customer (end customer view) or the workspace (admin view), expires, and is checked on every request: a customer token never reads another customer. |
| components | `@pricelab/embed` (planned name): web components for the usage view, the invoice with questions, and the margin card. |
| theming | your colours and font through CSS custom properties; light and dark follow your app. |

Customers can already ask about an invoice line today through the shareable invoice page in the app (`/api/i/{token}`), which the embed will replace.
