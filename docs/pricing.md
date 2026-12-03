# Billing: sell price over upstream cost

The internal gateway tracks token usage and upstream cost. The external
gateway keeps two cost layers:

- `cost` is the recorded usage cost at our configured rate.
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

`pricing.models` lists rates by `provider/model` in USD per
million tokens. The provider is the configured provider id; the model is the
provider's upstream model id. A matching entry sets the base sell rate.
The upstream list price is the default base rate. Matching also tries the client's
requested model id with the same provider, case-insensitively.

### Peak and off-peak pricing

The external gateway can apply daily sell-price multipliers to the serving
`provider/model`. For example, these periods apply 1.2× during the day and
0.6× overnight:

```toml
[[pricing.time_of_use.models."anthropic/claude-sonnet-4-5"]]
start = "09:00"
end = "18:00"
multiplier = 1.2

[[pricing.time_of_use.models."anthropic/claude-sonnet-4-5"]]
start = "23:00"
end = "07:00"
multiplier = 0.6
```

Use `HH:MM` in Beijing time (UTC+8). A start after the end crosses
midnight. Start times are inclusive and end times are exclusive. Periods for
the same route must have distinct start and end times and cannot overlap.
Outside a period the time multiplier is `1.0`.

Existing `utc_offset = "+08:00"` entries still load. For an older schedule
using another offset, convert the periods to Beijing time and remove
`utc_offset`.

The recorded cost uses the base sell price (or the known upstream price when no
custom rate exists) times the user-group and time multipliers. Upstream
cost uses the vendor rate. The gateway uses the request start time even
when a stream or retry crosses a period boundary. A group request uses
the period configured for the route that served it.

## Console and API

The Groups page has a Pricing card for provider/model sell prices, daily
periods, and user-group multipliers. `GET /config` returns these settings as
`pricing`. `PUT /config/pricing` replaces the complete pricing configuration.

From the terminal, `magpie-external price set deepseek/deepseek-chat --input 1.5
--output 4` upserts one entry without touching the rest, `price list` shows
our price next to the upstream list price, and `price rm` restores the
upstream list price as the base rate.

## Usage by API key

The external gateway records usage costs without requiring payment or
maintaining a balance. Account keys inherit the account's group multiplier.
An independent named key uses its own configured group. Requests can still
run when pricing is unavailable, and the usage table counts them as unpriced.

`/stats` exposes `recent_usage.by_api_key` over the selected time range.
Account keys appear as `account/key`, and
standalone keys use their configured name. A signed-in user can view all
keys for their account, and a user API key can view its own usage.
Administrators can audit every key and the actual provider/model.

Request details retain `api_key_name`, token usage, and costs. Records
written before key names were collected retain their original account and
cost details. They have no per-key attribution.

## Cache accounting

Only the cache reads reported by the provider use the cache-read rate.
When the upstream omits the cache-read count, the prompt is treated as a
cache miss for reads. Explicitly reported cache writes keep their own rate.

## Estimates

Not every number is reported by the provider, and the records say so:

- `usage_estimated` marks tokens the gateway estimated: streamed text with no
  usage frame or a prompt-length guess.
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

An external administrator session can see the upstream cost, margin, and
`by_route` audit layer. A regular account or its API key sees its own usage at
the configured sell price. Changing the caller's role changes the visible
fields in `/stats` and `/api/trace`.

The internal edition can split token access with an `admin_token` in the config:

```toml
token = "agents-see-this"
admin_token = "only-the-admin-sees-this"
```

With `admin_token` set, a request carrying the gateway token gets `cost`
at the configured rate. `/stats` and `/api/trace` drop
`upstream_cost`, `upstream_unpriced`, and the margin computed from them, and
`/stats` reports `"admin": false`. The admin token gets both layers and
`"admin": true`. Leaving `admin_token` empty keeps the single-token
behaviour where every caller sees both.

Configuration writes (`/config/*`) require the admin role. In the external
edition they also require a password session.

## Usage audit and retention

`magpie-external` keeps usage records in its local `magpie.db` across
restarts. Opening an existing SQLite history upgrades it in place and stops
the internal edition's startup trimming. Previously trimmed records cannot
be recovered by this migration. A configured legacy JSONL history file is
imported once per path and remains an optional export.

`/stats?from=<unix-ms>&to=<unix-ms>` includes the start and excludes the end.
The API Key and route totals cover all audit rows in that range. Request
details are served in pages of 100 using the response's `next_offset` as
the next `offset` query parameter. Ordinary users see their own account
or Key data. Administrators see the full route audit and upstream costs.
History follows account names and key names. Give a different customer a
new account name so they cannot inherit a previous customer's history.

An inference request gets a durable `incomplete` audit row before sending it
upstream. The completed row stores the captured usage and calculated
prices. A process interruption can leave the row `incomplete` with unknown
usage and cost. A detected audit write failure returns `503` from `/health`
and stops new upstream requests until the operator repairs storage and
restarts the gateway.

Back up the audit database together with the deployment's configuration
and secret files. Use a SQLite-aware backup or stop the service cleanly
before copying the data directory. Monitor disk space and review incomplete
records after recovery. The migration requires a pre-upgrade backup for
rollback to a binary that predates the audit schema.
