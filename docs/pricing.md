# Billing: sell price over upstream cost

Every request keeps two cost layers:

- `cost` is what we bill for the call.
- `upstream_cost` is the serving provider's listed price for the same tokens.

The console and `/stats` use `cost` as the main spend figure; request details
and the usage table also show the upstream cost and margin for the admin. Both
fields persist in JSONL and SQLite history, and older records without
`upstream_cost` still load normally.

## TOML

Pricing lives in the same TOML file as providers and groups:

```toml
[pricing]
markup = 1.2

[pricing.models."anthropic/claude-sonnet-4-5"]
input = 3.6
output = 18.0
cache_read = 0.36
cache_write = 4.5
```

`markup` scales the upstream estimate when no model override matches. `1.0`
sells at cost (the default), and `1.2` adds a 20% margin.

`pricing.models` lists explicit sell prices by `provider/model`, in USD per
million tokens, and overrides the multiplier. The provider is the configured
provider id; the model is the provider's upstream model id. Matching also
tries the client's requested model id with the same provider, case-insensitively.
An explicit provider/model price also prices a call when the upstream host has
no listed rate.

## Console and API

The Groups page has a Pricing card for the multiplier and per-model sell
prices. The same values are available at `PUT /config/pricing` and appear in
the `GET /config` snapshot as `pricing`.

The gateway records both layers at finish time. The serving base URL chooses
`upstream_cost`; the configured sell layer then chooses `cost`.
