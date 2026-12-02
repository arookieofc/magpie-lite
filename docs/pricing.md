# Billing: sell price over upstream cost

The internal gateway tracks token usage and upstream cost. The external
gateway keeps two cost layers:

- `cost` is what we bill for the call.
- `upstream_cost` is the serving provider's listed price for the same tokens.

The console and `/stats` use `cost` as the main spend figure; request details
and the usage table also show the upstream cost and margin for the admin. Both
fields persist in JSONL and SQLite history, and older records without
`upstream_cost` still load normally.

## TOML

Pricing lives in the same TOML file as providers and groups:

```toml
[pricing.models."anthropic/claude-sonnet-4-5"]
input = 3.6
output = 18.0
cache_read = 0.36
cache_write = 4.5
```

`pricing.models` lists the prices we charge, by `provider/model`, in USD per
million tokens. The provider is the configured provider id; the model is the
provider's upstream model id. A matching entry wins. When no entry matches,
the upstream list price is used as-is. Matching also tries the client's
requested model id with the same provider, case-insensitively.

## Console and API

The Groups page has a Pricing card for the provider/model sell prices. The
same values are available at `PUT /config/pricing` and appear in the
`GET /config` snapshot as `pricing`.

From the terminal, `magpie-external price set deepseek/deepseek-chat --input 1.5
--output 4` upserts one entry without touching the rest, `price list` shows
our price next to the upstream list price, and `price rm` drops the entry so
the model bills upstream again.

The gateway records both layers at finish time. The serving base URL chooses
`upstream_cost`; the configured sell layer chooses `cost` when it has a
matching provider/model price, otherwise `cost` falls back to `upstream_cost`.

## Wallets

The external gateway applies the caller's `pricing.group_multipliers` rate
to the selling price. API keys issued by an account share its group and
wallet. An independent named token uses its own name for billing.

User requests reserve an estimate based on the most expensive candidate in
the routing plan. The gateway settles the charge using measured usage and
the final route's price. Missing or insufficient credit returns HTTP 402
before dispatch. A price or ledger failure returns HTTP 503. If measured
usage exceeds the reservation, settlement can leave a negative balance.
Admin requests are exempt from balance deductions.

## Estimates

Not every number is reported by the provider, and the records say so:

- `usage_estimated` marks tokens the gateway estimated: streamed text with no
  usage frame, a prompt-length guess, or a locally inferred prefix-cache split.
- `upstream_cost_estimated` marks an `upstream_cost` whose rate came from a
  vendor fallback table or OpenRouter's catalog instead of the serving host's
  own listing.
- `cost_estimated` marks a `cost` that priced estimated usage or fell back to
  the upstream list rate. An explicit `pricing.models` entry over
  provider-reported usage is exact.

`/stats` aggregates the same flags as `estimated` and `upstream_estimated`
call counts. The console prefixes such figures with `≈`. A user-scoped token
still sees `estimated` (our own price is an estimate) but not
`upstream_estimated`.

## Who sees which layer

`admin_token` in the root of the config splits the response, not the price:

```toml
token = "agents-see-this"
admin_token = "only-the-admin-sees-this"
```

With `admin_token` set, a request carrying the gateway token gets `cost`
(what we charge) and nothing else; `/stats` and `/api/trace` drop
`upstream_cost`, `upstream_unpriced`, and the margin computed from them, and
`/stats` reports `"admin": false`. The admin token gets both layers and
`"admin": true`. Leaving `admin_token` empty keeps the single-token
behaviour where every caller sees both.

The same split governs the console: only the admin role may write
configuration (`/config/*`) and only it receives the `by_route` audit layer
that breaks grouped calls into the `provider/model` members that served them.
