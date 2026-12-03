# magpie-lite

One local gateway for every coding agent — a Rust rewrite of [magpie](https://github.com/yetone/magpie)'s core: any agent, any provider, one place.

```
Claude Code ─┐                                  ┌─ OpenAI-compatible (DeepSeek, Kimi, GLM, OpenRouter, Ollama, ...)
Codex ───────┤                                  ├─ Anthropic Messages
Gemini CLI ─┤─▶ magpie-lite gateway ─▶ IR ────▶└─ Gemini generateContent
OpenCode ────┤
Zed ─────────┘   Chat + Responses +
                 Anthropic + Gemini
                 translated per provider
```

## What works

- **Gateway** at `127.0.0.1:3426` speaking **OpenAI Chat Completions** (`/v1/chat/completions`), **OpenAI Responses** (`/v1/responses`), **Anthropic Messages** (`/v1/messages`), and **Gemini generateContent** (`/v1beta/models/...`)
- **Cross-protocol translation** through a neutral IR: requests, replies, and **SSE streams** — text, tool calls, reasoning deltas, usage
- **Native sealed reasoning**: Anthropic redacted thinking and Responses encrypted reasoning survive same-protocol history, JSON replies and SSE. Ciphertext and native reasoning IDs are not translated to other protocols; public summaries still translate. See `docs/sealed-reasoning.md` for evidence and limits.
- **Chat-bound tool history repair**: join split assistant calls, order parallel results, explicitly mark interrupted calls, and preserve orphan/late outputs as user content. Request-local ID repair avoids collisions; ambiguous simultaneous IDs fail safely. This repair does not mutate the shared IR or affect non-Chat upstreams. See `docs/tool-transcripts.md` for the tested contract.
- **Tool-returned images**: inline base64 and image URLs survive four-client/four-upstream request translation. Anthropic, Responses and Gemini keep images nested in the corresponding tool result; Chat sends text-only tool answers followed by source-labelled user images, after all parallel answers. No image fetching or file-ID resolution. See `docs/tool-transcripts.md` for evidence and limits.
- **Native Gemini image replies**: streaming and nonstreaming final images preserve MIME type, file references and thought signatures; thought/draft images are suppressed. Image output counts toward stream deadlines and prevents unsafe replay. Cross-client image stream rendering remains unsupported.
- **Upstream web-search results**: Anthropic hosted search, Gemini grounding and Responses search actions pass through the shared IR to Anthropic, Gemini and Responses replies, including SSE. Native Anthropic search IDs, block order, errors and encrypted results are retained; only public queries/sources cross providers. Gemini JSON replies retain results from multiple searches. Gemini SSE preserves later grounding/citation updates and deduplicates public queries/sources across cumulative updates; native-only metadata does not fabricate foreign search results. Search starts count as answer activity before arguments/results arrive, preventing unsafe replay; built-in search requests are supported separately below.
- **Built-in web-search requests**: four client dialects can enable provider-executed search alongside function tools. Native options are retained; bare search intent translates across protocols. Incompatible configured policies fail safely or use a compatible fallback rather than silently dropping restrictions. OpenRouter Chat uses its web plugin; xAI Responses omits the OpenAI sources include.
- **Providers** from one TOML file: Chat-compatible, Responses-compatible, Anthropic, or Gemini upstreams; console CRUD, bounded model discovery and connection checks, credential rotation and cooldown editing with immediate runtime updates
- **Model routing**: `deepseek/deepseek-chat` by provider id, `group/daily-coding` route chains with process-local `order`, `rotate`, `usage`, or smooth weighted `weight` scheduling, bare names by provider model lists with a default provider as the last resort, and optional conversation affinity (`auto`, `session`, `turn`, `off`); a busy patience (`--patience` seconds, unset 60, negative off, above 240 takes 240) keeps re-asking the members while every one of them is busy or transiently overloaded instead of failing the turn, with each ask-again counted on the request's record (`replans`, `replan_waited_ms`)
- **Default groups**: `group/llm`, `group/embedding`, `group/rerank` and `group/ocr` always exist and collect every provider's `models`, `embeddings`, `rerankers` and `ocrs` in provider order; an unfilled one shows no routes until a provider lists such a model. They stay listed while found groups are off, can be hidden with `group rm`, and a group you write with the same id wins.
- **Multi-key pools**: repeat `--api-key`; rejected/rate-limited keys are retried before route fallback, and `402`/`429` starts a cooldown from `Retry-After`, common duration/reset headers, absolute reset timestamps, or JSON error-body retry delays (60s fallback, per-provider `key_cooldown_ms` / `--key-cooldown-ms` override; `0` disables it). A per-provider `routing` policy spreads a pool by `order`, `rotate` (default), `usage` (least-recently-served token load), or `weight` (smooth weighted round-robin over per-key `--key-weight` shares of `0`-`1000`, cooling keys skipped)
- **Conversation affinity**: keep a conversation on the provider key slot that answered it so the vendor's prompt cache can keep hitting. `auto` follows the routing policy (`rotate` starts new turns elsewhere; other policies stick), `session` keeps every turn, `turn` keeps only while tool results are coming back, and `off` disables it. The decision is per provider key slot, persisted in `affinity.json` beside the config, and is not account/subscription affinity; see the CLI `--affinity` option and console selectors.
- **Failover**: routing-group routes, tried in order before any reply bytes are streamed when the active member is rate limited, out of quota, overloaded, or unreachable. Providers have no fallback of their own; compose one into a group to fail over.
- **Authentication**: the internal console uses a configured token, and the external console uses account credentials. Model clients supply their API key as Bearer, Anthropic `x-api-key`, or Gemini `x-goog-api-key`. `/health` stays public.
- **Separate web frontend**: run the React console independently from the Rust gateway (`cd crates/app && npm install && npm run dev`); Vite proxies API calls to `http://127.0.0.1:3426` by default, and a production build is written to `crates/app/ui/dist` for static hosting. The gateway serves APIs.
- **Request statistics**: token-protected `/stats`, `/config`, and `magpie-lite stats` show provider and per-key totals, token usage, statuses, latency, active secret-free key cooldowns, and recent request metadata (including which key slot served it, never the key); `recent_usage` adds per-asked-model aggregates over the recent window plus an admin-only `by_route` layer that splits grouped calls across the serving `provider/model` with both cost layers; `/stats?from=<unix-ms>&to=<unix-ms>` can filter that recent portion (`from` inclusive, `to` exclusive), and the protected web console exposes the same local-time range controls with validation, clear, and auto-refresh preservation; optional sanitized JSONL history keeps the window across restarts while process totals stay process-local
- **Conformance tests** for every translation direction, and end-to-end tests over real HTTP with mock Chat and Gemini upstreams

Native thinking/text/tool signature behavior and its limits are documented in
[docs/native-signatures.md](docs/native-signatures.md), with loopback fixtures
for native round trips, foreign-protocol isolation and safe stream commitment.

Function-only tool selection is normalized across all four protocols, with
request-local allowlist filtering and conservative errors for restrictions that
cannot be translated. See [docs/tool-choices.md](docs/tool-choices.md) for the
supported modes, native-only policies, and hosted-search boundary.

## Quick start

```sh
cargo build --release -p magpie-lite

# add a second provider to put in the group chain below
magpie-lite provider add kimi \
  --base-url https://api.moonshot.cn/v1 \
  --api-key sk-kimi... --models moonshot-v1-128k

# add a provider
magpie-lite provider add deepseek \
  --base-url https://api.deepseek.com/v1 \
  --api-key sk-one... --api-key sk-two... \
  --routing weight --key-weight 3 --key-weight 1 --affinity auto \
  --models deepseek-chat deepseek-reasoner --default

# known vendors (OpenAI, Anthropic, DeepSeek, Moonshot, Gemini, xAI,
# OpenRouter, Groq, SiliconFlow, Azure OpenAI) prefill capability
# metadata -- protocols, streaming, tools, vision -- from the base URL.
# `provider list` shows it; re-adding keeps customized metadata.

# add a named route chain agents pick as one model
magpie-lite group add daily-coding \
  --routing weight --route-weight 3 --route-weight 1 --affinity auto \
  --patience 120 \
  --route deepseek/deepseek-chat \
  --route kimi/moonshot-v1-128k

# run the gateway
magpie-lite serve
# in another terminal, launch the separate web frontend
cd crates/app && npm install && npm run dev
# open http://127.0.0.1:5173/ and enter the configured gateway token

# see provider/request/token totals
magpie-lite stats

# optionally keep sanitized recent history across restarts
magpie-lite serve --history-file 'D:\magpie\history.jsonl'
# or set history_path in config.toml
# without either, recent history lives in magpie.db beside the config
```

## Deployment editions

| Binary | Intended deployment | Included capabilities |
|---|---|---|
| `magpie-lite` | Internal gateway | Model routing and fallback groups, chat, embeddings, rerank, OCR, token roles, and upstream cost statistics |
| `magpie-external` | Customer-facing gateway | Chat protocol routes, model routing and fallback groups, password accounts, self-service API keys, selling prices, group multipliers, and per-key and per-route cost audit |

Build each release in a separate Cargo invocation. Cargo unifies dependency
features across packages in a single invocation, so requesting both binaries
together produces an internal binary that refuses to run. `GET /health`
reports the running `edition`.

The [GitLab pipeline and deployment guide](deploy/gitlab/README.md) covers
Linux release artifacts and HTTPS deployment of the external edition.

```sh
cargo build --release -p magpie-lite
cargo build --release -p magpie-external
# After replacing the placeholders in deployment-specific config copies:
magpie-lite --config ./internal/config.toml serve
magpie-external --config ./external/config.toml serve
```

The default config directory uses the binary name. Keep each deployment's
`config.toml`, `secrets.enc`, and `magpie.db` together in a separate
directory. For an existing installation with accounts or selling prices,
start `magpie-external` with `--config` pointing at the existing
config. Back up the config directory before upgrading. The external edition
requires a writable local SQLite database. Leave `token` and `admin_token` empty
for an account-based installation. Point the
shared console build at the intended gateway and it displays that edition's
features. Embeddings, rerank, and OCR are available in the internal edition.

For public deployments, run `magpie-external` on loopback and use an HTTPS
reverse proxy on the same host. Copy `Caddyfile.external.example`, set the
domain and the path to the built console, and set
`[ingress].trusted_proxy = "127.0.0.1"` in the gateway config. Keep the gateway
port private. The proxy must overwrite `X-Real-IP` with the connecting
client's address. The gateway ignores this header on other connections.

The external gateway limits login attempts per IP and globally, bounds
concurrent password verification, and limits inference RPM and concurrency
per downstream API key or account session. The `[ingress]` settings in the
external example show the defaults. Rejections return `429` with `Retry-After`.
An inference slot remains occupied through the response body, including SSE.

### Internal token authentication

The internal edition can opt in to serving beyond loopback with a private token:

```toml
token = "a-private-token"        # the default `magpie-lite` is public
admin_token = "a-private-admin"  # optional: admin role and upstream cost
```

`magpie-lite serve --host 0.0.0.0` refuses to start while the token is the
default or empty, because the console, the config editor, and every upstream
key sit behind that one token. Put a TLS-terminating reverse proxy in front of
the port; the gateway itself speaks plain HTTP.

With `admin_token` set, the admin token can change configuration and see
`upstream_cost` and the `by_route` audit layer. The gateway token carries
the `user` role and can call the enabled inference APIs and see its own
usage. On the external edition the user sees the selling price and the
administrator also sees the upstream cost and margin. `GET /auth/me`
reports the caller's role and permissions. An empty `admin_token` gives the
gateway token the admin role in the internal edition.

For one token per device or person, name them in the same file:

```toml
[[tokens]]
name = "laptop"
token = "a-private-token-for-the-laptop"
role = "user"            # user (default) | admin

[[tokens]]
name = "ops"
token = "a-private-token-for-ops"
role = "admin"
```

Each record's usage is kept under its name: the admin sees a
`by_principal` bucket beside `by_route`, while a user-scoped reply only
contains that caller's own requests. Secrets move into `secrets.enc` like
provider keys; the console's Groups page can also issue, rotate, and revoke
tokens (`/config/tokens`).

### Password accounts and API keys

The external console uses account/password logins. If the instance needs an
administrator account, run `magpie-external account init-admin` to create `BaiZhi`.
Set its initial password at the hidden terminal prompts. Running the command
again preserves the administrator's current password. Sign in with the account
name and password, then use **Groups → Password accounts** to change the password
or create other users. Changing the password ends the account's active sessions.
Accounts can also be managed without a running console:

```sh
magpie-external account add alice --role user   # prompts twice, input hidden
magpie-external account passwd alice
magpie-external account list
magpie-external account rm alice
```

Hand-edited TOML works too: write a plaintext `password` under
`[[accounts]]`, and the next `serve` hashes it,
moves the hash into `secrets.enc`, and removes the plaintext from the file.
Passwords must be 10–256 characters with no control characters; a TOML
`password` replaces the stored hash for that account.

The account can sign in on the login screen or exchange its password for a
session token:

```http
POST /auth/login
{"name": "alice", "password": "a long account password"}
```

The response carries an opaque bearer session token plus the account's role
and permissions. Sessions last 12 hours and live in memory, so restarting the
gateway signs everyone out; accounts and Argon2id password hashes survive in
`config.toml` plus the encrypted `secrets.enc`. Admins manage accounts at
`/config/accounts`; neither passwords nor hashes appear in `/config`, `/stats`,
or any account-management response. Console configuration requires a password
session. Use `magpie-external account passwd BaiZhi` on the host for password
recovery. The `magpie-external stats` command prompts for the account password
and accepts `--account` to select another account.

Signed-in accounts can issue or revoke their own API keys in the console or
through `/auth/keys`. Administrators can issue keys for users under **Groups →
Password accounts**. Each account key carries the user role and inherits its
billing group. Usage costs are tracked separately for each key. Deleting an
account revokes its API keys. Existing static credentials can still be used by
API clients.

### Prices and named tokens

The external sell-price layer and named `[[tokens]]` are editable from the
terminal. Named token management is available in both editions.

```sh
magpie-external price set deepseek/deepseek-chat --input 1.5 --output 4 --cache-read 0.15
magpie-external price list
magpie-external price rm deepseek/deepseek-chat

magpie-lite token add ci --role user    # samples a secret and prints it once
magpie-lite token rotate ci             # a new secret; the old one stops working
magpie-lite token list
magpie-lite token rm ci
```

Our price is the one users see on `/stats` and in the console; the upstream
list price stays in the admin layer. A model without a custom rate uses
the known upstream price. Each provider/model in a routing group uses
its own price when selected. A configured user group multiplier applies to
either price.

The external gateway records usage costs without collecting payments. See
the API key usage table for totals and the Requests page for individual
calls. For pricing details, see [pricing](docs/pricing.md).

## Streaming timeouts

The root of `config.toml` accepts three gateway-wide streaming safety limits:

```toml
stream_first_content_timeout_ms = 600000 # per attempt, includes response headers
stream_idle_timeout_ms = 300000          # waiting for the next upstream body chunk
stream_progress_timeout_ms = 0           # decoded content progress; 0 = off
```

These are the defaults for old files too. Set any value to `0` to disable it.
Nonempty text/reasoning, native opaque reasoning/signatures or a tool event satisfies the
first-content limit; model, role, usage, reasoning-item-start metadata and comment
heartbeats do not extend it. The idle limit resets on upstream transport bytes,
not downstream backpressure. The progress limit starts only after the first
real decoded content and resets only for later content: text, reasoning, sealed
reasoning, nonempty signatures, tools, images or search. Metadata, usage,
thinking-start, empty deltas and transport comments (including heartbeats) do
not reset it. Time spent waiting on a backpressured client is excluded.

Before committing a stream, first-content and read-idle timeouts can try a
configured fallback/group route (not another key on the same endpoint); after
commitment they end with one protocol error and keep observed partial usage.
The post-content progress timeout never continues, falls back, rotates a key,
or performs a reasoning-only re-ask. Header/error-body timeouts return HTTP 504
when no route remains and no keepalive has sent HTTP headers; otherwise they
become a stream error. Each attempt gets a fresh first-content/read-idle budget.
Nonstreaming requests are unchanged.

All three settings appear in protected GET `/config`; edit the TOML and restart to
change them (no timeout-edit API yet). They are not a total-duration limit.
See `docs/stream-lifecycle.md` for exact policies and remaining reference gaps.

## Streaming keepalive

Streaming Chat, Anthropic and Responses clients receive SSE comments while
waiting for upstream headers, opening metadata, or a quiet mid-answer stream:

```toml
stream_keepalive_interval_ms = 15000     # normal downstream comment interval
stream_keepalive_max_silence_ms = 300000 # stop after this much upstream silence
```

These defaults apply to old configuration files. Either value set to `0` disables
keepalive. Both appear in protected GET `/config`; edit the TOML and restart to
change them. Requests pin all streaming settings when they begin.

Only `: keepalive\n` is sent (no extra blank line), not opening model/usage from
an attempt that may still fail over. Key retries and group fallback remain
available before actual content, Responses opening release, or buffering safety
bounds commit an attempt. Fast HTTP failures retain their status; once a comment has sent
HTTP 200/SSE headers, a later HTTP failure becomes one protocol stream error,
never a JSON body or a success marker. Known non-2xx body reads do not send
comments. Gemini and all nonstreaming requests never get these comments.

Transport bytes, including ignored comments and partial frames, renew the
silence window. After a stream is handed off, upstream activity with no client
output can trigger a comment after a one-second gap (or the configured interval,
whichever is shorter). Reaching the silence cap stops comments, not the request;
new upstream activity resumes them. A fresh fallback attempt starts a fresh
window. Downstream comments never count as upstream progress or reset the
first-content/read-idle/progress deadlines, and they cannot satisfy clients
that require actual protocol events. No background worker is spawned: closing
the client connection drops pending work and preserves one final accounting
record.

## Responses opening-event hold budget

```toml
stream_responses_hold_timeout_ms = 240000 # request-wide budget; 0 disables
```

For streaming Responses clients only, this releases real buffered upstream
opening metadata when the request-wide budget expires, even if answer content
has not arrived. The default also applies to old configuration files and the
setting appears in protected GET `/config`. It works independently of SSE
comment keepalive, because some agents require actual protocol events.

The budget is shared across key, provider and group retries. Pending headers,
comments and usage-only input do not fabricate an opening event. Releasing an
opening commits that attempt: later failures become stream errors, not retries.
It does not start or reset first-content, upstream read-idle or progress
deadlines, and it is not a claim of real-Agent compatibility.

## Repetition-loop protection

`stream_loop_guard = true` is the root TOML default, including for older config
files. Set it to `false` and restart to disable it; protected GET `/config`
reports the setting. Requests pin it when they begin.

The guard observes streamed text and reasoning separately after all four
upstream dialects are decoded. A channel trips when its last **256 word-bearing
lines/sentences contain at most 24 different normalized units**, or when two
successive **4096-byte run-on units** repeat the same short pattern/few words.
It is a bounded heuristic, not a semantic judge; unusually repetitive valid
prose can trip it. Tool arguments, metadata and nonstreaming replies are excluded.

Already received content, including the triggering delta, is preserved. The
selected stream normally ends with one client-protocol error, not a successful
completion or a fallback/replay. When the first trip contains reasoning only
(no answer text and no tool call), Lite waits about one second and re-asks the
same provider/model/key slot at most once. Earlier reasoning is preserved, the
second upstream opening event is suppressed, and client/history usage is combined
across both attempts. After the pause, a fresh per-attempt first-content deadline
covers response headers and opening prefetch; read-idle and keepalive policies
also apply. Disconnecting the client cancels the pause or pending upstream work.
The second request counts as another attempt on the same key, not another routing
decision. A second loop, a re-ask failure, or any already-emitted answer/tool
output ends with one client-protocol error. Errors do not quote the repeated
reply; sanitized JSONL history stores neither prompt nor reply content. See
`docs/stream-lifecycle.md` for exact limits and reproducible fixture evidence.

## Gemini empty-reply recovery

Gemini upstreams that end without an answer are re-asked on the same
provider/model/key: once before commitment, or at most twice after ordinary stream
commitment (once for groups), with one-/two-second pauses. Earlier thinking stays
visible, and same-candidate usage is combined in client results and history.
Held exhaustion may try configured keys/routes; committed continuations never
rotate or fall back. Nonstreaming Gemini uses one held retry and returns 502 on
exhaustion. This budget is independent of reasoning-loop recovery.

Length limits, filter finishes, tool calls and image/search answers do not
trigger empty retries. Neither do vendor, JSON or transport errors. Other
upstream protocols keep valid empty-answer behavior. Gemini clean EOF after an
answer completes; an empty finish-reason string does not end a stream. The
feature does not add image/search stream events, subscription authentication or
dedicated prompt-feedback refusal rendering. See [stream lifecycle](docs/stream-lifecycle.md)
for limits, cancellation/accounting rules and synthetic fixture coverage.

## Safety-filtered replies

The four protocol adapters preserve content filtering separately from normal
completion and token limits. A held, answerless refusal may use configured
fallback routes, never credential retries or cooldown. Exhaustion returns a
sanitized HTTP 400; after output commits, the gateway does not replay a turn on
another backend. Malformed nonstream success replies return HTTP 502 rather
than empty success. See `docs/stream-lifecycle.md` for precise limits and tests.

## Editing providers

The protected web console can create, edit, and delete providers without restarting the gateway. Provider metadata and route lists are editable directly; API keys are never returned. When editing an existing provider, choose **Keep existing keys**, **Replace key pool**, or **No upstream authentication** explicitly. New requests use a saved provider immediately, while in-flight requests keep their original endpoint and credential snapshot.

The same API is available to other interfaces:

| Method | Endpoint | Body / response |
|---|---|---|
| POST | `/config/providers` | Provider JSON with id, protocol, base_url, optional capabilities, api_keys and models; 201 |
| PUT | `/config/providers/{id}` | Same body; omit `api_keys` to preserve saved credentials, use `[]` to clear them; omit `capabilities` to preserve metadata, use `{}` to clear it; 200 |
| DELETE | `/config/providers/{id}` | 200; deletion is rejected while a group still references the provider |

Optional fields include `name`, `models`, `embeddings`, `rerankers`, `ocrs`, `key_cooldown_ms`, `make_default`, and `capabilities`. Capability metadata accepts `supported_protocols` (`chat`, `responses`, `anthropic`, `gemini`) plus nullable `streaming`, `tools`, and `vision` booleans. An empty protocol list means the configured protocol; a non-empty list must include it and contain no duplicates. `null` means unknown, not unsupported. This metadata is currently for management/UI and does not change request translation or prove a live vendor feature probe. PUT replaces metadata: omitted lists become empty and an omitted/null cooldown inherits the gateway default. Only `api_keys` and `capabilities` have preserve-on-omission semantics (null also preserves for keys; `{}` explicitly clears capabilities). `make_default: true` selects the provider; false keeps the current default. Creating the first provider selects it automatically. Deleting the default selects the first remaining provider, or clears the default when none remain.
IDs permit ASCII letters, digits, hyphens and underscores; `group` is reserved. Base URLs require HTTP/HTTPS without embedded credentials, query strings, fragments or whitespace. Group routes name existing `provider/model`, `group/id`, or listed bare model IDs. CLI writes use the same validation and reference checks; adding a local provider may omit `--api-key`. As with the existing add command, CLI updates replace the supplied provider including its key pool.

`/config` returns `credential_count` (zero for no upstream auth), effective `key_cooldown_ms`, and nullable `key_cooldown_override_ms`. Endpoint/protocol/key-pool changes start a new process-local rotation schedule; metadata changes keep active cooldowns. A delayed quota rejection from an old request cannot cool a replacement key. Credentials remain in the local TOML file; a separate secret store is still planned.

GET `/config` and successful provider/group edits return a numeric `revision` and a quoted `ETag` (for example, `"2"`). Send that ETag as `If-Match` on POST/PUT/DELETE to reject stale writes with 409 without changing memory or disk. Bare numeric revisions are also accepted; malformed values return 400. Omitting the header or using `*` keeps legacy unconditional updates. The console sends its latest loaded revision. Revisions are persisted in the atomically replaced TOML document under the reserved `__magpie_lite.revision` table, so a gateway restart cannot reset the concurrency token. Legacy files without metadata start at revision 1. Gateway writes also take a bounded lock at `<config-path>.lock`; a lock held by another gateway returns 409.

Provider and group create/update/delete also accept an optional `Idempotency-Key` header (up to 200 bytes). For the same scope, key, and token-keyed HMAC-SHA256 request digest, the gateway replays the original secret-free snapshot without incrementing the revision; reusing a key with a different request returns 409. Entries are stored in `<config-path>.idempotency.json`, retaining the most recent 256 committed operations. The ledger never stores the token, provider credentials, or raw request body. A pending entry left by a crash fails closed with 409 rather than risking a duplicate write. Successful edits return the secret-free `/config` snapshot. Invalid provider IDs, protocols, URLs, models, and keys return 400. Duplicate providers return 409; missing providers return 404. Changes are persisted through the same atomic config update used by routing groups.

## Discovering models and testing providers

The provider editor offers **Discover models** and **Test connection** for both
saved providers and unsaved drafts. Discovery appends unique IDs to the draft
model list; it does not remove manually entered IDs. Save explicitly to publish
that list. Testing uses the chosen test model, or the first draft model, and sends
`Reply with OK.` as a short streaming request with a 64-output-token
limit, stopping at the first event that proves the selected protocol, so it
passes vendors that only serve streams. A vendor that answers the streamed
ask with a whole reply still passes on its envelope; one that turns streams
away with a 400 is asked once more without streaming. The reply names which
path won (`stream: true/false`). It may incur provider charges. A successful
test checks the selected
protocol's response envelope, not model quality or support for tools/images.

Both endpoints require the local gateway token:

| Method | Endpoint | Body / response |
|---|---|---|
| POST | `/config/provider-tools/models` | `{"provider": <provider-edit-json>}`; 200 with `{"models":["model-id"]}` |
| POST | `/config/provider-tools/test` | `{"provider": <provider-edit-json>,"model":"model-id"}`; 200 with `ok`, `protocol`, `model`, `stream` and `elapsed_ms` |

The draft uses the provider-edit fields above. An omitted/null `api_keys` reuses
credentials of the saved provider with the same ID; explicit keys replace them
for this operation only, and `[]` sends no authentication. Unknown IDs with no
keys are unauthenticated. Checks validate the draft endpoint/keys/model without
requiring other saved references to resolve. They work even when the
server was started without a writable configuration path.

Catalog endpoints are `/models` for Chat/Responses, `/v1/models` for Anthropic,
and `/models` for Gemini, relative to each protocol's documented base URL.
Anthropic uses `has_more` / `last_id` with `after_id` pagination; Gemini uses
`nextPageToken` / `pageToken`, strips `models/` from IDs and includes only models
advertising `generateContent`. Anthropic API keys use `x-api-key` plus
`anthropic-version` for both discovery and normal inference. Gemini uses
`x-goog-api-key`; Chat/Responses use Bearer authentication.

Each operation has a 30-second overall deadline, 5-second connection timeout,
10-second per-request timeout, 1 MiB cumulative success-body limit, at most
20 catalog pages per credential and 5000 unique models. At most the first eight
configured credentials are attempted, in saved order, retrying only HTTP
401/402/403/429/500/502/503/504. Redirects are not followed. Errors expose only
sanitized diagnostics and HTTP status codes, never upstream bodies or URLs.
Responses that echo provider credentials as model IDs are rejected.

Checks do not save configuration, alter live key rotation/cooldowns, log model
outputs or add gateway usage totals. Provider-side accounting is independent.
Catalogs unsupported by a compatible service can still be entered manually;
stream-only/specialized authentication services need a future probe adapter.
The current tests use isolated local HTTP fixtures, not paid live vendor keys.

## Editing routing groups

The web console can create, edit, and delete routing groups. Enter an ID such as
`daily-coding`, an optional display name, and one `provider/model` route per line
in fallback order. Agents select `group/daily-coding`. IDs allow ASCII letters,
digits, hyphens and underscores; routes require an existing provider and a nonempty
model. Models may be unlisted, for providers that discover them dynamically. Choose
`order` to always start at the first route, `rotate` to advance the starting route
for each request, `usage` to prefer routes with fewer attempts in this gateway
process, or `weight` for smooth weighted round-robin over per-route `--route-weight`
shares of `0`-`1000`. Weighted route zero is fallback-only; missing weights count as
`1`. Each group also accepts `affinity` (`auto` by default); `auto` follows
the route policy, `session` keeps a conversation on its first answering key slot,
`turn` keeps it only within a tool-return turn, and `off` disables affinity. All
remaining routes are still tried as fallbacks before response bytes are streamed.

Each group also accepts `first_token_timeout_ms` (default `0`, disabled), available
in the console as **First-content timeout (ms)** and from the CLI:

```sh
magpie-lite group add daily --route deepseek/deepseek-chat --route kimi/moonshot-v1-128k --first-token-timeout-ms 2000
```

For streaming requests, a non-final candidate gets one absolute budget covering
both response headers and its held opening. If it produces no content before
that budget, the gateway cancels it and tries the next group route without
spending its other keys or applying quota cooldown. The last available route
(in the selected routing order) and single-member groups have no group cap;
gateway-wide first-content/read-idle/progress limits still apply. Text, reasoning and
tool output commit the candidate. Releasing opening metadata via safety bounds
or the Responses hold budget also commits it, preventing any subsequent replay.
Usage, comments and empty text do not satisfy the content test. Nonstreaming
requests and already-known non-2xx HTTP error bodies
are not governed by this group budget. Configuration is pinned per request.
See `docs/stream-lifecycle.md` for the tested lifecycle and remaining gaps.

The following endpoints require the same local token as inference routes:

| Method | Endpoint | Body / response |
|---|---|---|
| POST | `/config/groups` | `{"id":"daily","name":"Daily","routing":"rotate","affinity":"auto","first_token_timeout_ms":2000,"routes":["deepseek/deepseek-chat"]}`; 201 on creation |
| PUT | `/config/groups/{id}` | Same body with matching ID; replaces name, routing, affinity, routes, and first-token budget (omitted affinity/budget reset to `auto`/0); 200 |
| DELETE | `/config/groups/{id}` | No body; 200 |

Successful edits return the secret-free `/config` snapshot. Invalid input returns
400, missing groups 404, and duplicate IDs 409.

Changes are written to the selected `--config` file (or the standard config path)
using a temporary file and replacement, then become visible to new requests and
model catalogs immediately. In-flight requests keep their original routing snapshot.
A failed save leaves the active configuration unchanged. Edits are serialized within
one gateway process. External file changes are detected before saving and return
409. The gateway also polls the config file and its sibling `secrets.enc` once a
second, so CLI or editor edits are published without a restart; in-flight requests
keep their original routing snapshot, and an invalid edit leaves the running
configuration in place. Run one gateway process per config file: the external-change
check does not lock out simultaneous writes from other processes. Comments and
formatting are rewritten when saving TOML.

Use [`config.example.toml`](config.example.toml) for the internal deployment
and [`config.external.example.toml`](config.external.example.toml) for the
customer-facing deployment. Copy the example to the deployment's config
directory or pass the copied file with `--config`, then fill in the tokens,
provider keys, and model IDs.

`serve --host` (default `127.0.0.1`), `serve --port`, and `serve --history-file`
remain runtime overrides and are not persisted by provider or group edits.
Embedded callers using `serve(config, port)` without a file path receive 503
for editing; use `serve_with_config_path` to enable it.

## Layout

| Crate | What it is |
|---|---|
| `crates/core` | The IR and the wire codecs (chat, responses, anthropic, gemini), streaming included |
| `crates/gateway` | The axum server, model routing, upstream clients, SSE translation |
| `crates/cli` | The `magpie-lite` gateway and provider/group management binary |
| `crates/external` | The `magpie-external` gateway with account and pricing management |

## Design

Every request is decoded into [`ir::CompletionRequest`](crates/core/src/ir.rs), every reply is built from `CompletionResponse`, and every stream passes through `StreamEvent`. A protocol plugs in as one decoder plus one encoder — never N-squared pairwise translators. This is magpie's design, kept.

Real loopback HTTP/1.1 tests verify that closing a client before response headers
releases pending upstream work, retains observed usage and persists exactly one
cancellation record, including after fallback. See [stream lifecycle](docs/stream-lifecycle.md)
for tested scope and remaining HTTP/2/keepalive limits.

Tests are the contract: `crates/core/tests/translation.rs` checks real wire shapes in every direction, and `crates/gateway/tests/e2e.rs` drives the whole server against mock Chat and Gemini upstreams, streaming included.

## Not yet (the roadmap)

- Agent configuration management
- A TUI
- Broader provider capability metadata and stream-only/specialized connection probes
- Specialized (vision/tool-call) connection probes (stream-only vendors already pass the streamed check)
- More routing policies, versioned admin API and separate management authentication

See [core parity tracker](docs/core-parity.md) for implementation evidence and remaining reference gaps.

## Safety

The test suites run against explicit temporary paths or child processes — never your real home.

## License

MIT, like magpie.
