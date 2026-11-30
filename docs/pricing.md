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

The gateway records both layers at finish time. The serving base URL chooses
`upstream_cost`; the configured sell layer chooses `cost` when it has a
matching provider/model price, otherwise `cost` falls back to `upstream_cost`.
