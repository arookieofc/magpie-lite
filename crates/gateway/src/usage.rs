//! Request accounting: enough history to see what the gateway has been doing,
//! without persisting conversation content or credentials.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use magpie_core::effort::Effort;
use magpie_core::ir::{CompletionRequest, Part, Role, Usage};
use magpie_store::{RequestRow, Store};
use serde::{Deserialize, Serialize};

/// How many recent request records are kept for `/stats`.
const RECENT_LIMIT: usize = 1_000;
const DB_BATCH_MAX: usize = 256;
const DB_FLUSH_INTERVAL: Duration = Duration::from_millis(50);
const DB_QUEUE_CAP: usize = 8_192;
/// How long shutdown waits for queued history before giving up.
const DB_FLUSH_TIMEOUT: Duration = Duration::from_secs(10);
const PREFIX_CACHE_TTL: Duration = Duration::from_secs(600);
const PREFIX_CACHE_MAX_BLOCKS: usize = 16_384;
const PREFIX_CACHE_MIN_TOKENS: u64 = 128;
const PREFIX_BLOCK_BYTES: usize = 256;

fn count_text_chars(text: &str) -> (u64, u64) {
    let mut ascii = 0u64;
    let mut non_ascii = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    (ascii, non_ascii)
}

fn estimate_tokens_from_counts(ascii: u64, non_ascii: u64) -> u64 {
    ascii.div_ceil(4) + non_ascii
}

/// Cumulative FNV-1a block checkpoints of a decoded prompt, used to estimate
/// KV prefix reuse when an upstream omits `cached_tokens` from `usage`.
#[derive(Debug, Clone, Default)]
pub struct PromptFingerprint {
    blocks: Vec<(u64, u32)>,
    est_input_tokens: u64,
}

#[cfg(feature = "external")]
impl PromptFingerprint {
    /// The locally estimated prompt size in tokens, for upper-bound holds.
    pub fn estimated_input_tokens(&self) -> u64 {
        self.est_input_tokens
    }
}

struct PrefixHasher {
    hash: u64,
    bytes_since_block: usize,
    ascii: u64,
    non_ascii: u64,
    blocks: Vec<(u64, u32)>,
}

impl PrefixHasher {
    fn new() -> Self {
        Self {
            hash: 0xcbf2_9ce4_8422_2325,
            bytes_since_block: 0,
            ascii: 0,
            non_ascii: 0,
            blocks: Vec::new(),
        }
    }

    fn est_tokens(&self) -> u64 {
        estimate_tokens_from_counts(self.ascii, self.non_ascii)
    }

    fn checkpoint(&mut self) {
        let tok = self.est_tokens().min(u32::MAX as u64) as u32;
        self.blocks.push((self.hash, tok));
        self.bytes_since_block = 0;
    }

    fn feed_tag(&mut self, tag: &[u8]) {
        for &b in tag {
            self.hash ^= b as u64;
            self.hash = self.hash.wrapping_mul(0x0100_0000_01b3);
        }
        self.hash ^= 0xff;
        self.hash = self.hash.wrapping_mul(0x0100_0000_01b3);
    }

    fn feed_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            if ch.is_ascii() {
                self.ascii += 1;
            } else {
                self.non_ascii += 1;
            }
            let bytes = ch.encode_utf8(&mut buf).as_bytes();
            for &b in bytes {
                self.hash ^= b as u64;
                self.hash = self.hash.wrapping_mul(0x0100_0000_01b3);
            }
            self.bytes_since_block += bytes.len();
            if self.bytes_since_block >= PREFIX_BLOCK_BYTES {
                self.checkpoint();
            }
        }
    }

    fn feed_part(&mut self, part: &Part) {
        self.feed_text(&part.text);
        if !part.name.is_empty() {
            self.feed_tag(b"tool");
            self.feed_text(&part.name);
        }
        if !part.id.is_empty() {
            self.feed_text(&part.id);
        }
        if !part.call_id.is_empty() {
            self.feed_text(&part.call_id);
        }
        if !part.url.is_empty() {
            self.feed_text(&part.url);
        }
        if !part.args.is_null() {
            self.feed_text(&part.args.to_string());
        }
        if let Some(search) = &part.search {
            self.feed_text(&search.query);
        }
        for img in &part.images {
            self.feed_part(img);
        }
    }
}

impl PromptFingerprint {
    /// Build cumulative prefix block hashes from a normalized request IR.
    pub fn from_request(req: &CompletionRequest) -> Self {
        let mut hasher = PrefixHasher::new();
        if !req.system.is_empty() {
            hasher.feed_tag(b"sys");
            for part in &req.system {
                hasher.feed_part(part);
            }
            hasher.checkpoint();
        }
        for msg in &req.messages {
            let role_tag = match msg.role {
                Role::User => b"usr" as &[u8],
                Role::Assistant => b"ast",
            };
            hasher.feed_tag(role_tag);
            for part in &msg.parts {
                hasher.feed_part(part);
            }
            hasher.checkpoint();
        }
        let est_input_tokens = hasher.est_tokens();
        Self {
            blocks: hasher.blocks,
            est_input_tokens,
        }
    }
}

#[derive(Debug, Default)]
struct PrefixCache {
    entries: HashMap<(String, String, u64), Instant>,
}

impl PrefixCache {
    fn match_and_record(
        &mut self,
        provider: &str,
        model: &str,
        fp: &PromptFingerprint,
    ) -> Option<(u64, u64)> {
        if fp.blocks.is_empty() || fp.est_input_tokens == 0 {
            return None;
        }
        let now = Instant::now();
        let mut matched_tokens = 0u64;
        for &(hash, cum_tokens) in &fp.blocks {
            let key = (provider.to_owned(), model.to_owned(), hash);
            if let Some(&seen) = self.entries.get(&key)
                && now.saturating_duration_since(seen) <= PREFIX_CACHE_TTL
            {
                matched_tokens = matched_tokens.max(cum_tokens as u64);
            }
        }
        for &(hash, _) in &fp.blocks {
            self.entries
                .insert((provider.to_owned(), model.to_owned(), hash), now);
        }
        if self.entries.len() > PREFIX_CACHE_MAX_BLOCKS {
            self.entries
                .retain(|_, seen| now.saturating_duration_since(*seen) <= PREFIX_CACHE_TTL);
            if self.entries.len() > PREFIX_CACHE_MAX_BLOCKS {
                let mut stamps: Vec<Instant> = self.entries.values().copied().collect();
                stamps.sort_unstable();
                let cutoff = stamps[stamps.len() / 2];
                self.entries.retain(|_, seen| *seen >= cutoff);
            }
        }
        (matched_tokens >= PREFIX_CACHE_MIN_TOKENS).then_some((matched_tokens, fp.est_input_tokens))
    }
}

/// Token accounting as reported by the provider that served a request.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct UsageSnapshot {
    /// Input (prompt) tokens, when reported.
    pub input: Option<u64>,
    /// Output (completion) tokens, when reported.
    pub output: Option<u64>,
    /// Tokens read from a prompt cache, when reported.
    pub cache_read: Option<u64>,
    /// Tokens written to a prompt cache, when reported.
    pub cache_write: Option<u64>,
    /// Output tokens spent on reasoning, when a protocol reports them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
}

impl From<&Usage> for UsageSnapshot {
    fn from(value: &Usage) -> Self {
        Self {
            input: value.input,
            output: value.output,
            cache_read: value.cache_read,
            cache_write: value.cache_write,
            reasoning: value.reasoning,
        }
    }
}

/// One completed (or failed) model request. No prompt or reply text is kept.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestRecord {
    /// The request's place in this process's finished-record sequence,
    /// assigned by `RequestLog::record` — `0` on records loaded from
    /// history or constructed by hand, a 1-based count otherwise. The
    /// Routing page keys its rows by it (the reference's `Route.ID`).
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub seq: u64,
    /// Unix time in milliseconds when the gateway received the request.
    pub started_unix_ms: u64,
    /// The protocol the agent used.
    pub client_protocol: String,
    /// The named token that sent the request, when the gateway knows it.
    /// The admin console groups usage by it; a user sees only their own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub principal: String,
    /// The user group whose sell-price multiplier applied to this call.
    /// Absent when the caller had no group. Older history lines predate it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// The model as the agent named it.
    pub requested_model: String,
    /// The provider id that served (or last tried) the request.
    pub provider: String,
    /// The provider's spelling of that model.
    pub upstream_model: String,
    /// Zero-based position in the provider's API-key pool. The key itself is
    /// deliberately not recorded.
    pub key_slot: usize,
    /// Every upstream send, in order: who was asked, at which reasoning
    /// level. Absent on history lines written before it was kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tries: Vec<TryRecord>,
    /// How many times the group's round was asked again within its
    /// patience — a lane-busy round or a transient vendor overload
    /// (the reference's replan, #1418). Absent when the first round
    /// served or stood. Older history lines predate it.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub replans: u64,
    /// Milliseconds waited between those rounds. Absent with `replans`.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub replan_waited_ms: u64,
    /// Whether the agent asked for SSE.
    pub stream: bool,
    /// `ok`, or a short failure kind.
    pub status: String,
    /// Whether the gateway rejected the request locally without asking a
    /// provider. Absent on older history lines.
    #[serde(default, skip_serializing_if = "is_false")]
    pub rejected: bool,
    /// Why a locally rejected request was stopped. Absent on older history
    /// lines and ordinary requests.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Gateway processing time.
    pub latency_ms: u64,
    /// Milliseconds from the request to the serving try's first bytes
    /// (the reference's `TTFT`). Absent on older history lines.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub ttft_ms: u64,
    /// Milliseconds from the request to the first visible answer text —
    /// a reasoning reply's speed counts only its answer, from here (the
    /// reference's `FirstText`). Absent when there was none.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub first_text_ms: u64,
    /// Provider usage, when reported.
    pub usage: UsageSnapshot,
    /// What the routing group's classifier was asked as the turn began,
    /// and said; absent when no rule waited on an intent. Older history
    /// lines predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classified: Option<crate::rules::Classified>,
    /// Which rule put the request's member first; absent when none
    /// matched. Older history lines predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<crate::rules::RuleTrace>,
    /// What we bill for the call in USD, after the pricing layer; absent
    /// when neither an explicit sell price nor an upstream price can price
    /// the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// The serving provider's listed cost in USD; absent when the model
    /// has no known upstream price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_cost: Option<f64>,
    /// Some tokens behind `usage` were estimated locally (streamed text
    /// without a usage frame, a prompt-length guess, or a prefix-cache
    /// split) rather than reported by the provider.
    #[serde(default, skip_serializing_if = "is_false")]
    pub usage_estimated: bool,
    /// `cost` is an estimate: it fell back to the upstream list price, or
    /// priced locally-estimated usage. An explicit sell price over
    /// provider-reported usage is exact.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cost_estimated: bool,
    /// `upstream_cost` came from a vendor fallback or OpenRouter's catalog
    /// instead of the serving host's own listed rate.
    #[serde(default, skip_serializing_if = "is_false")]
    pub upstream_cost_estimated: bool,
}

/// A reply's speed is its answer tokens over the ms from its first
/// content to its end — under this bound or over `MAX_DECODE_SPEED`
/// tok/s the reply came in one burst written before the window opened
/// and tells no speed (the reference's `DecodeWindow`).
const MIN_DECODE_MS: u64 = 100;
const MAX_DECODE_SPEED: u64 = 10_000;

impl RequestRecord {
    /// Answer tokens and the ms they took, when this record tells a
    /// speed: streamed (ttft known), some tokens written, window long
    /// enough, not impossibly fast. A reply that reasoned counts only
    /// its answer (output less reasoning) from first_text_ms.
    pub fn decode(&self) -> Option<(u64, u64)> {
        if self.status != "ok" || self.ttft_ms == 0 {
            return None;
        }
        let (out, start) = if self.usage.reasoning.unwrap_or(0) > 0 {
            if self.first_text_ms == 0 {
                return None;
            }
            (
                self.usage.output.unwrap_or(0) - self.usage.reasoning.unwrap_or(0),
                self.first_text_ms,
            )
        } else {
            (self.usage.output.unwrap_or(0), self.ttft_ms)
        };
        let w = self.latency_ms.checked_sub(start)?;
        if out == 0 || w < MIN_DECODE_MS || out.saturating_mul(1000) > MAX_DECODE_SPEED * w {
            return None;
        }
        Some((out, w))
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One upstream send: which member was asked, at which reasoning level
/// (the reference's `Try`, narrowed to what the record tells).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TryRecord {
    /// The provider id asked.
    pub provider: String,
    /// The provider's spelling of the model asked.
    pub model: String,
    /// Zero-based position in the provider's API-key pool.
    pub key_slot: usize,
    /// The reasoning level the send went at: `low` through `max`, `none`
    /// when the send asked for none, empty when it named none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
    /// Milliseconds the send waited for one of its key's slots and room
    /// in its minute before going; absent when it went at once (the
    /// reference's `Queued` on each try).
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub queued_ms: u64,
    /// The attempt's outcome as `record_attempt` counted it: `ok`, an HTTP
    /// status, or a short failure kind like `network_error` or `refusal`.
    /// Absent on history lines written before it was kept, and while the
    /// send is still under way.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    /// Milliseconds from the send's start until its outcome was known —
    /// reply headers and, for a stream, the end of prefetch (the
    /// reference's `Try.Millis`). Absent while under way.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub ms: u64,
    /// Milliseconds from the send's start to the upstream's first bytes —
    /// headers on a whole reply, the first SSE event on a stream (the
    /// reference's `Try.TTFT`/`firstMs`). Absent when never measured or
    /// no bytes ever came.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub first_ms: u64,
    /// Milliseconds the key rests after this try, when its failure set a
    /// cooldown (the reference's `Try.Rest`). Absent for tries that let
    /// the key serve again at once.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub rest_ms: u64,
}

/// Whether a `queued_ms` is absent from a try record.
fn u64_is_zero(value: &u64) -> bool {
    *value == 0
}

/// The level a send went at for its try record: the wire name, `none`
/// when the send asked for none, empty when it named none.
pub fn sent_effort(effort: Option<Effort>) -> String {
    match effort {
        None | Some(Effort::Unspecified) => String::new(),
        Some(Effort::Off) => "none".to_owned(),
        Some(level) => level.wire_level().unwrap_or("").to_owned(),
    }
}

/// Per-key totals inside a provider. Slot names are stable, secret-free ids.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct KeyStats {
    /// Upstream attempts made with this key, including fallback attempts.
    pub attempts: u64,
    /// Attempts accepted for handoff (after opening prefetch for SSE). A later
    /// streaming error still makes the final request record unsuccessful.
    pub successes: u64,
    /// Attempts that were rejected, failed, or could not connect.
    pub errors: u64,
}

/// Request and token totals over an arbitrary history window.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RecentUsageStats {
    /// Completed or failed records in the window.
    pub requests: u64,
    /// Records whose final status was not `ok`.
    pub errors: u64,
    /// Records for which the provider reported at least one usage field.
    pub requests_with_usage: u64,
    /// Summed reported input tokens.
    pub input_tokens: u64,
    /// Summed reported output tokens.
    pub output_tokens: u64,
    /// Summed reported prompt-cache read tokens.
    pub cache_read_tokens: u64,
    /// Summed reported prompt-cache write tokens.
    pub cache_write_tokens: u64,
    /// Summed gateway latency.
    pub total_latency_ms: u64,
    /// Mean gateway latency, rounded down.
    pub average_latency_ms: Option<u64>,
    /// Summed reasoning tokens (inside output_tokens).
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// Summed sell cost in USD for calls that could be priced.
    #[serde(default)]
    pub cost: f64,
    /// Summed upstream list cost in USD for calls with a known vendor rate.
    #[serde(default)]
    pub upstream_cost: f64,
    /// Calls with tokens but no known upstream rate.
    #[serde(default)]
    pub upstream_unpriced: u64,
    /// Calls whose `cost` is an estimate (see [`RequestRecord::cost_estimated`]).
    #[serde(default)]
    pub estimated: u64,
    /// Calls whose `upstream_cost` is an estimate.
    #[serde(default)]
    pub upstream_estimated: u64,
    /// Calls with tokens but no known price (the reference's Unpriced).
    #[serde(default)]
    pub unpriced: u64,
    /// Replies whose decode speed was measured (streamed, timed).
    #[serde(default)]
    pub decode_n: u64,
    /// Milliseconds those replies took to write their answer, summed.
    #[serde(default)]
    pub decode_ms: u64,
    /// Answer tokens written in that time, summed.
    #[serde(default)]
    pub decode_out: u64,
}

impl RecentUsageStats {
    /// Drop the admin layer: what the vendor lists is not a user's
    /// business, and the sell `cost` already says what they are charged.
    pub fn hide_upstream(&mut self) {
        self.upstream_cost = 0.0;
        self.upstream_unpriced = 0;
        self.upstream_estimated = 0;
    }

    fn absorb(&mut self, record: &RequestRecord) {
        self.requests = self.requests.saturating_add(1);
        if record.status != "ok" {
            self.errors = self.errors.saturating_add(1);
        }
        if record.usage.input.is_some()
            || record.usage.output.is_some()
            || record.usage.cache_read.is_some()
            || record.usage.cache_write.is_some()
        {
            self.requests_with_usage = self.requests_with_usage.saturating_add(1);
        }
        self.input_tokens = self
            .input_tokens
            .saturating_add(record.usage.input.unwrap_or(0));
        self.output_tokens = self
            .output_tokens
            .saturating_add(record.usage.output.unwrap_or(0));
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(record.usage.cache_read.unwrap_or(0));
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(record.usage.cache_write.unwrap_or(0));
        self.reasoning_tokens = self
            .reasoning_tokens
            .saturating_add(record.usage.reasoning.unwrap_or(0));
        self.total_latency_ms = self.total_latency_ms.saturating_add(record.latency_ms);
        if let Some(cost) = record.cost {
            self.cost += cost;
            if record.cost_estimated {
                self.estimated = self.estimated.saturating_add(1);
            }
        } else if record.usage.input.is_some() || record.usage.output.is_some() {
            self.unpriced = self.unpriced.saturating_add(1);
        }
        if let Some(cost) = record.upstream_cost {
            self.upstream_cost += cost;
            if record.upstream_cost_estimated {
                self.upstream_estimated = self.upstream_estimated.saturating_add(1);
            }
        } else if record.usage.input.is_some() || record.usage.output.is_some() {
            self.upstream_unpriced = self.upstream_unpriced.saturating_add(1);
        }
        if let Some((out, ms)) = record.decode() {
            self.decode_n = self.decode_n.saturating_add(1);
            self.decode_ms = self.decode_ms.saturating_add(ms);
            self.decode_out = self.decode_out.saturating_add(out);
        }
    }

    fn finish(&mut self) {
        self.average_latency_ms = self.total_latency_ms.checked_div(self.requests);
    }

    /// Share of the prompt read from the cache (the reference's
    /// `Totals.HitRate`); `None` when no call reported prompt tokens.
    pub fn hit_rate(&self) -> Option<f64> {
        let p = self
            .input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens);
        (p > 0).then(|| self.cache_read_tokens as f64 / p as f64)
    }

    /// Mean answer speed over the measured replies, tokens a second
    /// (the reference's summed `Decode` speed).
    pub fn speed(&self) -> Option<f64> {
        (self.decode_ms > 0).then(|| self.decode_out as f64 / (self.decode_ms as f64 / 1000.0))
    }
}

/// Aggregate usage over the recent-history window loaded in this process.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RecentUsageSummary {
    /// Totals for the whole window.
    pub totals: RecentUsageStats,
    /// Totals by provider id.
    pub by_provider: BTreeMap<String, RecentUsageStats>,
    /// Totals by the model name the agent selected: what a user sees.
    pub by_model: BTreeMap<String, RecentUsageStats>,
    /// Admin audit layer: totals by the route that actually served the
    /// request (`provider/upstream_model`), so a `group/x` call is split
    /// across its members. Cleared from user-scoped replies.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_route: BTreeMap<String, RecentUsageStats>,
    /// Admin audit layer: totals by the named token that sent the request.
    /// Cleared from user-scoped replies.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_principal: BTreeMap<String, RecentUsageStats>,
}

impl RecentUsageSummary {
    /// Drop the admin-only upstream layer from every bucket.
    pub fn hide_upstream(&mut self) {
        self.totals.hide_upstream();
        for stats in self.by_provider.values_mut() {
            stats.hide_upstream();
        }
        for stats in self.by_model.values_mut() {
            stats.hide_upstream();
        }
        self.by_route.clear();
        self.by_principal.clear();
    }
}

/// Per-provider totals. Missing usage fields count as zero.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProviderStats {
    /// Requests routed to this provider.
    pub requests: u64,
    /// Requests that did not finish with status `ok`.
    pub errors: u64,
    /// Summed reported input tokens.
    pub input_tokens: u64,
    /// Summed reported output tokens.
    pub output_tokens: u64,
    /// Attempt totals by zero-based key slot.
    pub keys: BTreeMap<String, KeyStats>,
}

/// One key's concurrency lane: who holds slots, who waits, and the bound.
/// `who` is the provider id, or the provider id plus a stable key
/// fingerprint (`provider#hex`), never a secret.
#[derive(Debug, Clone, Serialize)]
pub struct LaneSnapshot {
    /// The lane's key: provider id or provider id plus key fingerprint.
    pub who: String,
    /// Requests out at the vendor on this lane now.
    pub busy: usize,
    /// Requests queued behind them, in turn.
    pub waiting: usize,
    /// The lane's `max_concurrency` bound.
    pub limit: u32,
}

/// One key's rolling-minute usage: how many requests it sent the vendor
/// in the last 60 seconds.
#[derive(Debug, Clone, Serialize)]
pub struct RpmSnapshot {
    /// The minute's key: provider id or provider id plus key fingerprint.
    pub who: String,
    /// Requests counted in its minute now.
    pub used: usize,
}

/// The complete `/stats` response.
#[derive(Debug, Clone, Serialize)]
pub struct StatsSnapshot {
    /// Whether this reply carries the admin layer (`upstream_cost` and
    /// margin). False for a user-scoped gateway token.
    pub admin: bool,
    /// Requests routed by this gateway process.
    pub total_requests: u64,
    /// Requests whose final status was not `ok`.
    pub errors: u64,
    /// Totals by provider id.
    pub providers: BTreeMap<String, ProviderStats>,
    /// Active key cooldowns by provider id and stable slot number.
    pub key_cooldowns: crate::config::KeyCooldownSnapshotMap,
    /// Live concurrency lanes by key: busy and queued requests with the
    /// bound. Empty when no lane is held or waited on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<LaneSnapshot>,
    /// Rolling-minute usage by key: what each key sent the vendor in the
    /// last 60 seconds. Empty when no key sent anything lately.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rpm: Vec<RpmSnapshot>,
    /// Usage totals over the recent-history window.
    pub recent_usage: RecentUsageSummary,
    /// The most recent records, oldest first.
    pub recent_requests: Vec<RequestRecord>,
    /// Classifiers that could not say when last asked, oldest first: a
    /// group whose classifier fails says so on its card.
    pub classifier_status: Vec<crate::classify::ClassifierStatus>,
}

impl StatsSnapshot {
    /// Narrow the recent window to one caller's records.
    pub fn retain_principal(&mut self, name: &str) {
        self.recent_requests
            .retain(|record| record.principal == name);
        self.recent_usage = summarize_recent(&self.recent_requests);
    }

    /// A user-scoped reply keeps the sell layer only: the upstream price
    /// and the margin come off the totals and every recent record.
    pub fn hide_upstream_costs(&mut self) {
        self.admin = false;
        self.recent_usage.hide_upstream();
        for record in &mut self.recent_requests {
            record.upstream_cost = None;
        }
    }
}

/// Request totals and recent history for one gateway process.
///
/// When a history file is configured, completed records are appended as JSONL
/// and the most recent bounded window is loaded on startup. Otherwise the
/// embedded SQLite database (`magpie.db` beside the config) plays the same
/// role. Aggregate totals
/// intentionally remain process-local: reloading only the recent window cannot
struct DbWriterState {
    queue: VecDeque<RequestRecord>,
    in_flight: bool,
    flush_now: bool,
    stopping: bool,
    /// The writer thread died; nothing drains the queue any more.
    dead: bool,
    dropped: u64,
}

struct DbWriter {
    shared: Arc<(Mutex<DbWriterState>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl std::fmt::Debug for DbWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbWriter").finish_non_exhaustive()
    }
}

impl DbWriter {
    fn new(store: Arc<Store>) -> Self {
        let shared = Arc::new((
            Mutex::new(DbWriterState {
                queue: VecDeque::new(),
                in_flight: false,
                flush_now: false,
                stopping: false,
                dead: false,
                dropped: 0,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("magpie-db-writer".to_owned())
            .spawn(move || {
                // A panic here must not leave `flush` waiting on a thread
                // that no longer exists.
                let shared = Arc::clone(&worker_shared);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    db_writer_loop(store, worker_shared)
                }));
                if result.is_err() {
                    let (lock, wake) = &*shared;
                    let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.dead = true;
                    state.in_flight = false;
                    state.stopping = true;
                    state.dropped = state.dropped.saturating_add(state.queue.len() as u64);
                    state.queue.clear();
                    drop(state);
                    wake.notify_all();
                    tracing::error!(
                        "request-history writer panicked; later records are dropped from history"
                    );
                }
            })
            .expect("spawn magpie-db-writer thread");
        Self {
            shared,
            handle: Some(handle),
        }
    }

    fn enqueue(&self, record: RequestRecord) {
        let (lock, wake) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.dead {
            state.dropped = state.dropped.saturating_add(1);
            return;
        }
        if state.queue.len() >= DB_QUEUE_CAP {
            state.dropped = state.dropped.saturating_add(1);
            if state.dropped == 1 || state.dropped.is_multiple_of(1000) {
                tracing::warn!(
                    dropped = state.dropped,
                    "request history DB queue full; dropping metadata record"
                );
            }
            return;
        }
        state.queue.push_back(record);
        if state.queue.len() == 1 || state.queue.len() >= DB_BATCH_MAX {
            wake.notify_one();
        }
    }

    fn flush(&self) {
        let (lock, wake) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if (state.queue.is_empty() && !state.in_flight) || state.dead {
            return;
        }
        state.flush_now = true;
        wake.notify_all();
        let deadline = Instant::now() + DB_FLUSH_TIMEOUT;
        while (!state.queue.is_empty() || state.in_flight) && !state.dead {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                tracing::warn!(
                    queued = state.queue.len(),
                    "request-history flush timed out; the rest is dropped"
                );
                return;
            }
            state = wake
                .wait_timeout(state, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }
}

impl Drop for DbWriter {
    fn drop(&mut self) {
        {
            let (lock, wake) = &*self.shared;
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.stopping = true;
            wake.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn db_writer_loop(store: Arc<Store>, shared: Arc<(Mutex<DbWriterState>, Condvar)>) {
    let (lock, wake) = &*shared;
    loop {
        let batch: Vec<RequestRecord> = {
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            while state.queue.is_empty() {
                state.flush_now = false;
                wake.notify_all();
                if state.stopping {
                    return;
                }
                state = wake
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if state.queue.len() < DB_BATCH_MAX && !state.flush_now && !state.stopping {
                let deadline = Instant::now() + DB_FLUSH_INTERVAL;
                while state.queue.len() < DB_BATCH_MAX && !state.flush_now && !state.stopping {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    state = wake
                        .wait_timeout(state, left)
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .0;
                }
            }
            let take = state.queue.len().min(DB_BATCH_MAX);
            let mut out = Vec::with_capacity(take);
            for _ in 0..take {
                if let Some(record) = state.queue.pop_front() {
                    out.push(record);
                }
            }
            state.in_flight = !out.is_empty();
            out
        };

        if batch.is_empty() {
            continue;
        }

        let mut rows = Vec::with_capacity(batch.len());
        for record in &batch {
            match serde_json::to_string(record) {
                Ok(body_json) => rows.push(RequestRow {
                    started_ms: record.started_unix_ms as i64,
                    provider: record.provider.clone(),
                    status: record.status.clone(),
                    input_tokens: record.usage.input.unwrap_or(0) as i64,
                    output_tokens: record.usage.output.unwrap_or(0) as i64,
                    body_json,
                }),
                Err(error) => {
                    tracing::warn!("could not serialize request history: {error}");
                }
            }
        }
        if let Err(error) = store.append_requests(&rows) {
            tracing::warn!("could not store request history: {error}");
        }

        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.in_flight = false;
        if state.queue.is_empty() {
            state.flush_now = false;
            wake.notify_all();
        }
    }
}

/// reconstruct trustworthy lifetime totals or every historical key attempt.
#[derive(Debug)]
pub struct RequestLog {
    total_requests: u64,
    errors: u64,
    providers: BTreeMap<String, ProviderStats>,
    recent_requests: VecDeque<RequestRecord>,
    sink: Option<File>,
    /// Background batch writer for the embedded history database.
    db_writer: Option<DbWriter>,
    /// Monotonic counter bumped on every finished request, for the
    /// `/api/trace` long-poll: a page asks for what changed `after` its
    /// last seq. Process-local; a restarted log starts at 0 and the
    /// page resyncs when the seq it reads is lower than the one it held.
    seq: u64,
    /// Wakes `/api/trace?wait=1` readers when `seq` moves. The sender is
    /// held here so `record` notifies under the same lock; receivers are
    /// cheap clones handed out per request.
    trace_wake: tokio::sync::watch::Sender<u64>,
    /// Local prefix cache tracker used to estimate prompt prefix reuse when
    /// an upstream omits `cached_tokens`.
    prefix_cache: PrefixCache,
}

impl Default for RequestLog {
    fn default() -> Self {
        Self {
            total_requests: 0,
            errors: 0,
            providers: BTreeMap::new(),
            recent_requests: VecDeque::new(),
            sink: None,
            db_writer: None,
            seq: 0,
            trace_wake: tokio::sync::watch::channel(0).0,
            prefix_cache: PrefixCache::default(),
        }
    }
}

impl RequestLog {
    /// Subscribe to `seq` changes for `/api/trace?wait=1`.
    pub fn trace_subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.trace_wake.subscribe()
    }

    /// Open (and create when needed) a JSONL history file.
    ///
    /// Invalid or truncated lines are ignored so a crash during an append or a
    /// manually damaged file cannot make the gateway refuse to start.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let existing = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let file = OpenOptions::new().append(true).create(true).open(path)?;

        let mut log = Self {
            sink: Some(file),
            ..Self::default()
        };
        for line in existing.lines() {
            let Ok(record) = serde_json::from_str::<RequestRecord>(line) else {
                continue;
            };
            log.recent_requests.push_back(record);
            while log.recent_requests.len() > RECENT_LIMIT {
                log.recent_requests.pop_front();
            }
        }
        Ok(log)
    }

    /// Open the embedded SQLite history database, loading the most recent
    /// bounded window. Damaged rows are skipped, never fatal — the same
    /// tolerance as [`RequestLog::open`].
    pub fn open_db(path: &Path) -> anyhow::Result<Self> {
        let store = Store::open(path)?;
        Self::open_with_store(Arc::new(store))
    }

    /// Open the recent window from an already-open database, so the
    /// request log and other state can share one connection pool entry.
    pub fn open_with_store(store: Arc<Store>) -> anyhow::Result<Self> {
        let recent = store.load_recent(RECENT_LIMIT)?;
        let mut log = Self {
            db_writer: Some(DbWriter::new(store)),
            ..Self::default()
        };
        for body in recent {
            let Ok(record) = serde_json::from_value::<RequestRecord>(body) else {
                continue;
            };
            log.recent_requests.push_back(record);
        }
        Ok(log)
    }

    /// Wait for any queued SQLite history records to be committed to disk.
    pub fn flush(&self) {
        if let Some(writer) = self.db_writer.as_ref() {
            writer.flush();
        }
    }

    fn match_and_record_prefix(
        &mut self,
        provider: &str,
        model: &str,
        fp: &PromptFingerprint,
    ) -> Option<(u64, u64)> {
        self.prefix_cache.match_and_record(provider, model, fp)
    }

    /// Record one concrete upstream key attempt. Finished request totals are
    /// counted separately by [`RequestLog::record`].
    pub fn record_attempt(&mut self, provider: &str, key_slot: usize, status: &str) {
        const SMALL_SLOTS: [&str; 16] = [
            "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15",
        ];
        let stats = if let Some(existing) = self.providers.get_mut(provider) {
            existing
        } else {
            self.providers.entry(provider.to_owned()).or_default()
        };
        let key = if let Some(slot_str) = SMALL_SLOTS.get(key_slot) {
            if let Some(existing) = stats.keys.get_mut(*slot_str) {
                existing
            } else {
                stats.keys.entry((*slot_str).to_owned()).or_default()
            }
        } else {
            stats.keys.entry(key_slot.to_string()).or_default()
        };
        key.attempts = key.attempts.saturating_add(1);
        if status == "ok" {
            key.successes = key.successes.saturating_add(1);
        } else {
            key.errors = key.errors.saturating_add(1);
        }
    }

    /// Add one finished record and update every aggregate.
    pub fn record(&mut self, mut record: RequestRecord) {
        self.seq = self.seq.saturating_add(1);
        record.seq = self.seq;
        self.persist(&record);
        if let Some(writer) = self.db_writer.as_ref() {
            writer.enqueue(record.clone());
        }
        self.total_requests = self.total_requests.saturating_add(1);
        let ok = record.status == "ok";
        if !ok {
            self.errors = self.errors.saturating_add(1);
        }

        let stats = if let Some(existing) = self.providers.get_mut(record.provider.as_str()) {
            existing
        } else {
            self.providers.entry(record.provider.clone()).or_default()
        };
        stats.requests = stats.requests.saturating_add(1);
        if !ok {
            stats.errors = stats.errors.saturating_add(1);
        }
        stats.input_tokens = stats
            .input_tokens
            .saturating_add(record.usage.input.unwrap_or(0));
        stats.output_tokens = stats
            .output_tokens
            .saturating_add(record.usage.output.unwrap_or(0));

        self.recent_requests.push_back(record);
        while self.recent_requests.len() > RECENT_LIMIT {
            self.recent_requests.pop_front();
        }
        // Receivers that only poll `borrow()` see the latest seq on
        // their next look; `wait=1` readers are woken here.
        let _ = self.trace_wake.send(self.seq);
    }

    /// The log's change counter: `0` until the first request finishes,
    /// then one more per record. Read with [`RequestLog::trace_since`].
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The records that finished after `after`: everything when the log
    /// restarted below the caller's seq, else the tail since it. Returns
    /// the records plus the current seq, oldest first.
    pub fn trace_since(&self, after: u64) -> (u64, Vec<RequestRecord>) {
        // seq counts records since the process started; history loaded
        // from disk predates it, so `after` alone cannot address them.
        // The recent window's own started_unix_ms would mix them in, so
        // the trace only ever serves this process's records: the first
        // `seq` entries of the window are this run's, in order, while
        // anything older was loaded and is skipped.
        let this_run = self.seq as usize;
        let skip = self.recent_requests.len().saturating_sub(this_run);
        let served: Vec<RequestRecord> = self
            .recent_requests
            .iter()
            .skip(skip)
            .skip(after as usize)
            .cloned()
            .collect();
        (self.seq, served)
    }

    /// A consistent copy for JSON rendering.
    pub fn snapshot(&self) -> StatsSnapshot {
        self.snapshot_filtered(None, None)
    }

    /// Return a consistent copy with the recent-history portion bounded by a
    /// Unix-millisecond range. `from` is inclusive and `to` is exclusive;
    /// process lifetime totals and key state remain unfiltered.
    pub fn snapshot_filtered(&self, from: Option<u64>, to: Option<u64>) -> StatsSnapshot {
        let recent_requests = self
            .recent_requests
            .iter()
            .filter(|record| {
                from.is_none_or(|from| record.started_unix_ms >= from)
                    && to.is_none_or(|to| record.started_unix_ms < to)
            })
            .cloned()
            .collect::<Vec<_>>();
        StatsSnapshot {
            admin: true,
            total_requests: self.total_requests,
            errors: self.errors,
            providers: self.providers.clone(),
            key_cooldowns: BTreeMap::new(),
            lanes: Vec::new(),
            rpm: Vec::new(),
            recent_usage: summarize_recent(&recent_requests),
            recent_requests,
            classifier_status: Vec::new(),
        }
    }

    /// Append one sanitized record. Statistics still update if the disk write
    /// fails; history is useful, but never more important than serving.
    fn persist(&mut self, record: &RequestRecord) {
        let Some(sink) = self.sink.as_mut() else {
            return;
        };
        let result: anyhow::Result<()> = (|| {
            let line = serde_json::to_string(record)?;
            writeln!(sink, "{line}")?;
            sink.flush()?;
            Ok(())
        })();
        if let Err(error) = result {
            tracing::warn!("could not append request history: {error}");
        }
    }
}

fn summarize_recent(records: &[RequestRecord]) -> RecentUsageSummary {
    let mut summary = RecentUsageSummary::default();
    for record in records {
        summary.totals.absorb(record);
        summary
            .by_provider
            .entry(record.provider.clone())
            .or_default()
            .absorb(record);
        summary
            .by_model
            .entry(record.requested_model.clone())
            .or_default()
            .absorb(record);
        summary
            .by_route
            .entry(served_route(record).into_owned())
            .or_default()
            .absorb(record);
        if !record.principal.is_empty() {
            summary
                .by_principal
                .entry(record.principal.clone())
                .or_default()
                .absorb(record);
        }
    }
    summary.totals.finish();
    for stats in summary.by_provider.values_mut() {
        stats.finish();
    }
    for stats in summary.by_model.values_mut() {
        stats.finish();
    }
    for stats in summary.by_route.values_mut() {
        stats.finish();
    }
    for stats in summary.by_principal.values_mut() {
        stats.finish();
    }
    summary
}

/// The route that actually served a record, so a group request audits per
/// member. A record that never reached a provider keeps the name the agent
/// asked for.
fn served_route(record: &RequestRecord) -> Cow<'_, str> {
    if record.provider.is_empty() || record.upstream_model.is_empty() {
        Cow::Borrowed(record.requested_model.as_str())
    } else {
        Cow::Owned(format!("{}/{}", record.provider, record.upstream_model))
    }
}

/// Tracks one request from routing until its reply or stream finishes.
pub struct RequestTracker {
    log: Arc<Mutex<RequestLog>>,
    started_at: Instant,
    record: RequestRecord,
    usage: Usage,
    reask_usage: Usage,
    /// Base URL of the route now under way, for price lookup at finish.
    base_url: String,
    /// Our sell prices layered over the upstream list price.
    #[cfg(feature = "external")]
    pricing: crate::config::PricingConfig,
    /// When the current attempt's first bytes arrived (request timeline),
    /// for the record's TTFT.
    first_content: Option<Instant>,
    /// First non-empty streamed token/delta (text, reasoning, or tool call args).
    first_token: Option<Instant>,
    /// First visible answer text timing within this attempt.
    first_text: Option<Instant>,
    /// Prefix fingerprint captured at request start for local cache estimation.
    prompt_fp: Option<PromptFingerprint>,
    /// Streamed output character counts accumulated when upstream omits `usage`.
    stream_out_ascii: u64,
    stream_out_non_ascii: u64,
    /// The index into `record.tries` the current send occupies and when
    /// it went out; `record_attempt` writes the outcome there. A reask
    /// of the same candidate keeps its try (the reference's Try).
    try_index: Option<usize>,
    try_started: Option<Instant>,
    /// The balance ledger this call is metered with, when the caller has
    /// one, and the amount taken before the send.
    #[cfg(feature = "external")]
    balance_hold: Option<(crate::balance::BalanceLedger, magpie_store::BalanceHold)>,
    finished: bool,
}

impl RequestTracker {
    /// Start tracking after the request has been decoded and routed.
    pub fn new(
        log: Arc<Mutex<RequestLog>>,
        client_protocol: &str,
        principal: &str,
        request: &CompletionRequest,
        provider: &str,
        upstream_model: &str,
        key_slot: usize,
    ) -> Self {
        Self {
            log,
            started_at: Instant::now(),
            record: RequestRecord {
                seq: 0,
                started_unix_ms: unix_ms(),
                client_protocol: client_protocol.to_owned(),
                principal: principal.to_owned(),
                group: String::new(),
                requested_model: request.model.clone(),
                provider: provider.to_owned(),
                upstream_model: upstream_model.to_owned(),
                key_slot,
                tries: Vec::new(),
                replans: 0,
                replan_waited_ms: 0,
                stream: request.stream,
                status: "incomplete".to_owned(),
                rejected: false,
                error: String::new(),
                latency_ms: 0,
                ttft_ms: 0,
                first_text_ms: 0,
                usage: UsageSnapshot::default(),
                classified: None,
                rule: None,
                cost: None,
                upstream_cost: None,
                usage_estimated: false,
                cost_estimated: false,
                upstream_cost_estimated: false,
            },
            usage: Usage::default(),
            reask_usage: Usage::default(),
            base_url: String::new(),
            #[cfg(feature = "external")]
            pricing: crate::config::PricingConfig::default(),
            first_content: None,
            first_token: None,
            first_text: None,
            prompt_fp: None,
            stream_out_ascii: 0,
            stream_out_non_ascii: 0,
            try_index: None,
            try_started: None,
            #[cfg(feature = "external")]
            balance_hold: None,
            finished: false,
        }
    }

    /// Store the request's prompt prefix fingerprint for local cache estimation.
    pub fn set_prompt_fingerprint(&mut self, fp: PromptFingerprint) {
        self.prompt_fp = Some(fp);
    }

    /// Name the user group whose sell-price multiplier applies to this call.
    #[cfg(feature = "external")]
    pub fn set_group(&mut self, group: &str) {
        self.record.group = group.to_owned();
    }

    /// Bill this call against a metered balance: `held` USD was already
    /// taken, so finishing refunds it and charges the recorded cost.
    #[cfg(feature = "external")]
    pub fn set_balance(
        &mut self,
        ledger: crate::balance::BalanceLedger,
        held: magpie_store::BalanceHold,
    ) {
        self.balance_hold = Some((ledger, held));
    }

    /// Observe a non-empty streamed output fragment (text, thinking, or tool args)
    /// to refine TTFT and estimate output tokens when the upstream omits `usage`.
    pub fn observe_stream_delta(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.first_token.is_none() {
            self.first_token = Some(Instant::now());
        }
        let (ascii, non_ascii) = count_text_chars(text);
        self.stream_out_ascii = self.stream_out_ascii.saturating_add(ascii);
        self.stream_out_non_ascii = self.stream_out_non_ascii.saturating_add(non_ascii);
    }

    /// The serving route's base URL for price lookup; written with the
    /// route, so a fallback to a different vendor prices right.
    pub fn set_base_url(&mut self, base_url: &str) {
        self.base_url = base_url.to_owned();
    }

    /// Apply the configured sell-price layer at finish.
    #[cfg(feature = "external")]
    pub fn set_pricing(&mut self, pricing: &crate::config::PricingConfig) {
        self.pricing = pricing.clone();
    }

    /// The first visible answer text arrived in the current attempt —
    /// a reasoning reply's decode speed counts from here, not TTFT.
    pub fn first_answer_text(&mut self) {
        if self.first_text.is_none() {
            self.first_text = Some(Instant::now());
        }
    }

    /// What the routing group's classifier was asked as the turn began,
    /// and said, for the request's record.
    pub fn set_classified(&mut self, classified: Option<crate::rules::Classified>) {
        self.record.classified = classified;
    }

    /// Which rule put the request's member first, for the request's
    /// record; `None` when none matched.
    pub fn set_rule_trace(&mut self, trace: Option<crate::rules::RuleTrace>) {
        self.record.rule = trace;
    }

    /// Record a concrete upstream attempt without waiting for the full
    /// reply. The status also lands on the try the send is recorded as
    /// (the last `push_try`), with the send's elapsed time; a reask of
    /// the same candidate writes over the same try, as the reference's
    /// Try does. A call with no try under way only counts the aggregate.
    pub fn record_attempt(&mut self, provider: &str, key_slot: usize, status: &str) {
        lock(&self.log).record_attempt(provider, key_slot, status);
        let Some(index) = self.try_index else {
            return;
        };
        let elapsed = self
            .try_started
            .map(|started| elapsed_ms(started.elapsed()))
            .unwrap_or(0);
        if let Some(try_) = self.record.tries.get_mut(index) {
            try_.status = status.to_owned();
            try_.ms = elapsed;
        }
    }

    /// How long the key rests because of the current try's outcome, for
    /// its record: a quota or rate-limit cooldown set from this send's
    /// failure. Written once, before the pool moves on.
    pub fn rest_try(&mut self, rest: Duration) {
        let Some(index) = self.try_index else {
            return;
        };
        if let Some(try_) = self.record.tries.get_mut(index) {
            try_.rest_ms = elapsed_ms(rest);
        }
    }

    /// The current send's first bytes arrived: stamp the try's
    /// time-to-first, once. Headers on a whole reply, the first event of
    /// a stream; a send that never produced bytes keeps 0.
    pub fn first_bytes(&mut self) {
        if self.first_content.is_none() {
            self.first_content = Some(Instant::now());
        }
        let Some(index) = self.try_index else {
            return;
        };
        let Some(started) = self.try_started else {
            return;
        };
        if let Some(try_) = self.record.tries.get_mut(index)
            && try_.first_ms == 0
        {
            try_.first_ms = elapsed_ms(started.elapsed());
        }
    }

    /// Replace the route after fallback chooses a different provider.
    pub fn set_route(&mut self, provider: &str, upstream_model: &str, key_slot: usize) {
        self.record.provider = provider.to_owned();
        self.record.upstream_model = upstream_model.to_owned();
        self.record.key_slot = key_slot;
    }

    /// Note one upstream send's reasoning level and how long it waited
    /// for a slot and minute room, on the try `begin_attempt` opened.
    /// A send refused before this — its lane full or its minute out —
    /// keeps a try whose effort is empty.
    pub fn push_try(
        &mut self,
        provider: &str,
        model: &str,
        key_slot: usize,
        effort: &str,
        queued_ms: u64,
    ) {
        if self.try_index.is_none() {
            self.begin_attempt(provider, model, key_slot);
        }
        if let Some(try_) = self
            .try_index
            .and_then(|index| self.record.tries.get_mut(index))
        {
            try_.effort = effort.to_owned();
            try_.queued_ms = queued_ms;
        }
    }

    /// Note one more round asked again within the group's patience, and
    /// how long the wait before it was (the reference's replan, #1418).
    pub fn note_replan(&mut self, waited_ms: u64) {
        self.record.replans += 1;
        self.record.replan_waited_ms = self.record.replan_waited_ms.saturating_add(waited_ms);
    }

    /// Switch accounting before awaiting a concrete attempt, so cancellation
    /// records the actual route and never combines different attempts' usage.
    pub fn begin_attempt(&mut self, provider: &str, upstream_model: &str, key_slot: usize) {
        self.set_route(provider, upstream_model, key_slot);
        self.usage = Usage::default();
        self.reask_usage = Usage::default();
        self.record.tries.push(TryRecord {
            provider: provider.to_owned(),
            model: upstream_model.to_owned(),
            key_slot,
            effort: String::new(),
            queued_ms: 0,
            status: String::new(),
            ms: 0,
            first_ms: 0,
            rest_ms: 0,
        });
        self.try_index = Some(self.record.tries.len() - 1);
        self.try_started = Some(Instant::now());
    }

    /// Begin a same-candidate reask without mixing different routes or keys.
    pub fn begin_reask(&mut self) {
        self.reask_usage = add_usage(&self.reask_usage, &self.usage);
        self.usage = Usage::default();
    }

    /// Usage across the initial attempt and its same-candidate reasks.
    pub fn total_usage(&self) -> Usage {
        add_usage(&self.reask_usage, &self.usage)
    }

    /// Keep observed usage even if the response body is dropped mid-stream.
    pub fn observe_usage(&mut self, usage: &Usage) {
        self.usage.merge(usage);
    }

    /// Whether the request already recorded its final status. A reply replayed
    /// from a whole upstream answer finishes before its stream is drained, so
    /// its terminal frame must not account for the same reply twice.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Record the final status. Later calls (including Drop) are no-ops.
    pub fn finish(&mut self, status: &str, usage: &Usage) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.record.status = status.to_owned();
        self.record.latency_ms = elapsed_ms(self.started_at.elapsed());
        self.usage.merge(usage);
        let mut total = self.total_usage();
        let prompt_fp = self.prompt_fp.take();
        let mut usage_estimated = false;
        if status == "ok" {
            if self.record.stream
                && total.output.is_none()
                && (self.stream_out_ascii + self.stream_out_non_ascii) > 0
            {
                total.output = Some(
                    estimate_tokens_from_counts(self.stream_out_ascii, self.stream_out_non_ascii)
                        .max(1),
                );
                usage_estimated = true;
            }
            if total.input.is_none()
                && let Some(fp) = &prompt_fp
                && fp.est_input_tokens > 0
            {
                total.input = Some(fp.est_input_tokens);
                usage_estimated = true;
            }
        }
        // The serving try's first token (or first bytes) on the request timeline
        // is the request's TTFT; visible answer text stamps first_text.
        self.record.ttft_ms = self
            .first_token
            .or(self.first_content)
            .map(|at| elapsed_ms(at.duration_since(self.started_at)))
            .unwrap_or(0);
        self.record.first_text_ms = self
            .first_text
            .map(|at| elapsed_ms(at.duration_since(self.started_at)))
            .unwrap_or(0);
        // A try still under way when the request ended — the client hung
        // up mid-send, or a local stop came before the send did — takes
        // the request's own status, and its ms runs to the end.
        if let Some(index) = self.try_index
            && let Some(try_) = self.record.tries.get_mut(index)
            && try_.status.is_empty()
        {
            try_.status = status.to_owned();
            try_.ms = self
                .try_started
                .map(|started| elapsed_ms(started.elapsed()))
                .unwrap_or(0);
        }
        let mut log = lock(&self.log);
        let mut estimated_cache_raw_input = None;
        if status == "ok"
            && let Some(fp) = prompt_fp
            && !self.record.provider.is_empty()
            && !self.record.upstream_model.is_empty()
            && let Some((matched, est_total)) =
                log.match_and_record_prefix(&self.record.provider, &self.record.upstream_model, &fp)
            && total.cache_read.is_none()
        {
            let raw_input = total.input.unwrap_or(est_total);
            let ratio = (matched as f64 / est_total as f64).min(0.98);
            let est_cache = ((raw_input as f64) * ratio).round() as u64;
            if est_cache > 0 {
                total.cache_read = Some(est_cache);
                total.input = Some(raw_input.saturating_sub(est_cache));
                estimated_cache_raw_input = Some(raw_input);
                usage_estimated = true;
            }
        }
        self.record.usage = UsageSnapshot::from(&total);
        let quote = if !self.base_url.is_empty() {
            magpie_router::prices::quote_of(&self.base_url, &self.record.upstream_model)
        } else {
            None
        };
        let upstream_cost = quote.map(|q| {
            let p = q.price;
            if let Some(raw_in) = estimated_cache_raw_input
                && p.cache_read == 0.0
            {
                p.cost(
                    raw_in,
                    total.output.unwrap_or(0),
                    0,
                    total.cache_write.unwrap_or(0),
                )
            } else {
                p.cost(
                    total.input.unwrap_or(0),
                    total.output.unwrap_or(0),
                    total.cache_read.unwrap_or(0),
                    total.cache_write.unwrap_or(0),
                )
            }
        });
        self.record.upstream_cost = upstream_cost;
        self.record.upstream_cost_estimated =
            upstream_cost.is_some() && !quote.is_some_and(|q| q.listed);
        #[cfg(feature = "external")]
        let sell = self.pricing.sell_quote_with(
            &self.record.provider,
            &self.record.requested_model,
            &self.record.upstream_model,
            (
                total.input.unwrap_or(0),
                total.output.unwrap_or(0),
                total.cache_read.unwrap_or(0),
                total.cache_write.unwrap_or(0),
            ),
            estimated_cache_raw_input,
            upstream_cost,
            self.pricing.multiplier_for(&self.record.group),
        );
        #[cfg(not(feature = "external"))]
        let sell = upstream_cost.map(|cost| (cost, false));
        self.record.cost = sell.map(|(cost, _)| cost);
        self.record.cost_estimated = sell.is_some_and(|(_, exact)| !exact || usage_estimated);
        self.record.usage_estimated = usage_estimated;
        #[cfg(feature = "external")]
        if let Some((ledger, held)) = self.balance_hold.take() {
            ledger.settle(
                &self.record.principal,
                held,
                self.record.cost.unwrap_or(0.0),
            );
        }
        log.record(self.record.clone());
    }

    /// Record a request stopped locally without an upstream send.
    pub fn finish_rejected(&mut self, reason: &str) {
        if self.finished {
            return;
        }
        self.record.rejected = true;
        self.record.error = reason.to_owned();
        self.finish("rejected", &Usage::default());
    }
}

impl Drop for RequestTracker {
    fn drop(&mut self) {
        self.finish("client_disconnected", &Usage::default());
    }
}

fn add_counter(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.saturating_add(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn add_usage(left: &Usage, right: &Usage) -> Usage {
    Usage {
        input: add_counter(left.input, right.input),
        output: add_counter(left.output, right.output),
        cache_read: add_counter(left.cache_read, right.cache_read),
        cache_write: add_counter(left.cache_write, right.cache_write),
        reasoning: add_counter(left.reasoning, right.reasoning),
    }
}

fn lock(log: &Mutex<RequestLog>) -> std::sync::MutexGuard<'_, RequestLog> {
    log.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn elapsed_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn history_path(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_nanos();
        std::env::temp_dir().join(format!(
            "magpie-lite-{label}-{}-{unique}.jsonl",
            std::process::id()
        ))
    }

    fn record(index: u64, status: &str) -> RequestRecord {
        RequestRecord {
            seq: 0,
            started_unix_ms: index,
            client_protocol: "chat".into(),
            principal: "tester".into(),
            group: String::new(),
            requested_model: format!("mock/model-{index}"),
            provider: "mock".into(),
            upstream_model: format!("model-{index}"),
            key_slot: index as usize,
            tries: Vec::new(),
            replans: 0,
            replan_waited_ms: 0,
            stream: index.is_multiple_of(2),
            status: status.into(),
            rejected: false,
            error: String::new(),
            latency_ms: index,
            ttft_ms: 0,
            first_text_ms: 0,
            usage: UsageSnapshot {
                input: Some(index),
                output: Some(index + 1),
                cache_read: None,
                cache_write: None,
                reasoning: None,
            },
            classified: None,
            rule: None,
            cost: None,
            upstream_cost: None,
            usage_estimated: false,
            cost_estimated: false,
            upstream_cost_estimated: false,
        }
    }

    #[test]
    fn a_user_scope_snapshot_hides_the_upstream_layer() {
        let mut log = RequestLog::default();
        let mut priced = record(1, "ok");
        priced.cost = Some(0.03);
        priced.upstream_cost = Some(0.02);
        log.record(priced);

        let mut view = log.snapshot();
        view.hide_upstream_costs();
        assert!(!view.admin);
        assert_eq!(view.recent_usage.totals.cost, 0.03);
        assert_eq!(view.recent_usage.totals.upstream_cost, 0.0);
        assert_eq!(view.recent_usage.totals.upstream_unpriced, 0);
        assert_eq!(view.recent_requests[0].cost, Some(0.03));
        assert_eq!(view.recent_requests[0].upstream_cost, None);
        assert!(
            view.recent_usage.by_route.is_empty(),
            "the route audit layer is admin-only"
        );
        assert!(
            log.snapshot().admin,
            "the raw snapshot keeps the admin layer"
        );
        assert!(!log.snapshot().recent_usage.by_route.is_empty());
    }

    #[test]
    fn a_user_scope_snapshot_keeps_only_its_own_records() {
        let mut log = RequestLog::default();
        let mut laptop = record(1, "ok");
        laptop.principal = "laptop".into();
        log.record(laptop);
        let mut phone = record(2, "ok");
        phone.principal = "phone".into();
        log.record(phone);

        let mut view = log.snapshot();
        assert_eq!(view.recent_usage.by_principal.len(), 2);
        assert_eq!(view.recent_usage.by_principal["laptop"].requests, 1);
        assert_eq!(view.recent_usage.by_principal["phone"].requests, 1);

        view.retain_principal("laptop");
        view.hide_upstream_costs();
        assert_eq!(view.recent_requests.len(), 1);
        assert_eq!(view.recent_requests[0].principal, "laptop");
        assert!(view.recent_usage.by_principal.is_empty());
        assert_eq!(view.recent_usage.totals.requests, 1);
    }

    #[test]
    fn recent_usage_summarizes_the_loaded_window() {
        let mut log = RequestLog::default();
        log.record(record(1, "ok"));
        log.record(record(2, "upstream_error"));
        let mut fallback = record(20, "ok");
        fallback.provider = "backup".into();
        fallback.requested_model = "group/daily-coding".into();
        fallback.usage.cache_read = Some(5);
        log.record(fallback);

        let summary = log.snapshot().recent_usage;
        assert_eq!(summary.totals.requests, 3);
        assert_eq!(summary.totals.errors, 1);
        assert_eq!(summary.totals.requests_with_usage, 3);
        assert_eq!(summary.totals.input_tokens, 23);
        assert_eq!(summary.totals.output_tokens, 26);
        assert_eq!(summary.totals.cache_read_tokens, 5);
        assert_eq!(summary.totals.total_latency_ms, 23);
        assert_eq!(summary.totals.average_latency_ms, Some(7));

        let mock = &summary.by_provider["mock"];
        assert_eq!(mock.requests, 2);
        assert_eq!(mock.errors, 1);
        assert_eq!(mock.input_tokens, 3);
        assert_eq!(mock.output_tokens, 5);

        let backup = &summary.by_provider["backup"];
        assert_eq!(backup.requests, 1);
        assert_eq!(backup.input_tokens, 20);
        assert_eq!(backup.cache_read_tokens, 5);
        // The user-facing layer keeps what the agent asked for.
        assert_eq!(summary.by_model["group/daily-coding"].requests, 1);
        assert_eq!(summary.by_model["mock/model-1"].requests, 1);
        assert_eq!(summary.by_model["mock/model-2"].errors, 1);
        // The admin layer splits the group across the served members.
        assert_eq!(summary.by_route["backup/model-20"].requests, 1);
        assert!(!summary.by_route.contains_key("group/daily-coding"));
        assert_eq!(summary.by_route["mock/model-1"].requests, 1);
        assert_eq!(summary.by_route["mock/model-2"].errors, 1);
    }

    #[test]
    fn group_requests_are_summarized_per_served_member() {
        let mut log = RequestLog::default();
        let mut kin = record(1, "ok");
        kin.requested_model = "group/daily-coding".into();
        kin.provider = "kin".into();
        kin.upstream_model = "gpt-6.1-terra:medium".into();
        let mut local = record(2, "ok");
        local.requested_model = "group/daily-coding".into();
        local.provider = "toubiaoling".into();
        local.upstream_model = "Qwen3.8-27B:medium".into();
        log.record(kin);
        log.record(local);

        let summary = log.snapshot().recent_usage;
        assert_eq!(summary.by_model.len(), 1);
        assert_eq!(summary.by_model["group/daily-coding"].requests, 2);
        assert_eq!(summary.by_route.len(), 2);
        assert_eq!(summary.by_route["kin/gpt-6.1-terra:medium"].requests, 1);
        assert_eq!(
            summary.by_route["toubiaoling/Qwen3.8-27B:medium"].requests,
            1
        );
        assert!(!summary.by_route.contains_key("group/daily-coding"));
        // A record that never reached a provider falls back to what was asked.
        let mut rejected = record(3, "rejected");
        rejected.requested_model = "group/daily-coding".into();
        rejected.provider = String::new();
        rejected.upstream_model = String::new();
        log.record(rejected);
        let summary = log.snapshot().recent_usage;
        assert_eq!(summary.by_model["group/daily-coding"].requests, 3);
        assert_eq!(summary.by_model["group/daily-coding"].errors, 1);
        assert_eq!(summary.by_route["group/daily-coding"].requests, 1);
        assert_eq!(summary.by_route["group/daily-coding"].errors, 1);
    }
    #[test]
    fn history_round_trips_recent_metadata_only() {
        let path = history_path("round-trip");
        let mut log = RequestLog::open(&path).unwrap();
        log.record(record(7, "ok"));
        drop(log);

        let reloaded = RequestLog::open(&path).unwrap();
        let snapshot = reloaded.snapshot();
        assert_eq!(snapshot.total_requests, 0);
        assert!(snapshot.providers.is_empty());
        assert_eq!(snapshot.recent_requests.len(), 1);
        assert_eq!(snapshot.recent_requests[0].requested_model, "mock/model-7");

        let text = fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "seq",
                "started_unix_ms",
                "client_protocol",
                "principal",
                "requested_model",
                "provider",
                "upstream_model",
                "key_slot",
                "stream",
                "status",
                "latency_ms",
                "usage"
            ]
        );
        fs::remove_file(&path).ok();
    }

    #[test]
    fn history_round_trips_both_cost_layers() {
        let path = history_path("cost-layers");
        let mut log = RequestLog::open(&path).unwrap();
        let mut priced = record(9, "ok");
        priced.cost = Some(0.03);
        priced.upstream_cost = Some(0.02);
        log.record(priced);
        drop(log);

        let reloaded = RequestLog::open(&path).unwrap();
        let record = &reloaded.snapshot().recent_requests[0];
        assert_eq!(record.cost, Some(0.03));
        assert_eq!(record.upstream_cost, Some(0.02));
        fs::remove_file(&path).ok();
    }

    fn db_path(label: &str) -> PathBuf {
        let mut path = history_path(label);
        path.set_extension("db");
        path
    }

    #[test]
    fn db_round_trips_recent_window() {
        let path = db_path("db-round-trip");
        let mut log = RequestLog::open_db(&path).unwrap();
        log.record(record(7, "ok"));
        log.record(record(8, "upstream_error"));
        drop(log);

        let reloaded = RequestLog::open_db(&path).unwrap();
        let snapshot = reloaded.snapshot();
        // Aggregates stay process-local, like the JSONL history.
        assert_eq!(snapshot.total_requests, 0);
        assert!(snapshot.providers.is_empty());
        assert_eq!(snapshot.recent_requests.len(), 2);
        assert_eq!(snapshot.recent_requests[0].requested_model, "mock/model-7");
        assert_eq!(snapshot.recent_requests[1].status, "upstream_error");

        for suffix in ["", "-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let _ = fs::remove_file(PathBuf::from(sidecar));
        }
    }

    #[test]
    fn invalid_history_lines_are_ignored_and_appending_continues() {
        let path = history_path("invalid");
        fs::write(&path, "{not json\n").unwrap();

        let mut log = RequestLog::open(&path).unwrap();
        assert!(log.snapshot().recent_requests.is_empty());
        log.record(record(1, "upstream_error"));
        drop(log);

        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "{not json");
        let reloaded = RequestLog::open(&path).unwrap();
        assert_eq!(reloaded.snapshot().recent_requests.len(), 1);
        fs::remove_file(&path).ok();
    }

    #[test]
    fn history_keeps_only_the_recent_window() {
        let path = history_path("window");
        let mut log = RequestLog::open(&path).unwrap();
        for index in 0..(RECENT_LIMIT as u64 + 2) {
            log.record(record(index, "ok"));
        }
        drop(log);

        let reloaded = RequestLog::open(&path).unwrap();
        let snapshot = reloaded.snapshot();
        assert_eq!(snapshot.recent_requests.len(), RECENT_LIMIT);
        assert_eq!(snapshot.recent_requests[0].requested_model, "mock/model-2");
        assert_eq!(
            snapshot.recent_requests.last().unwrap().requested_model,
            format!("mock/model-{}", RECENT_LIMIT + 1)
        );
        fs::remove_file(&path).ok();
    }
    #[test]
    fn filtered_snapshot_uses_inclusive_from_and_exclusive_to() {
        let mut log = RequestLog::default();
        log.record(record(10, "ok"));
        log.record(record(20, "upstream_error"));
        log.record(record(30, "ok"));

        let snapshot = log.snapshot_filtered(Some(10), Some(30));
        assert_eq!(snapshot.total_requests, 3);
        assert_eq!(snapshot.recent_requests.len(), 2);
        assert_eq!(snapshot.recent_requests[0].started_unix_ms, 10);
        assert_eq!(snapshot.recent_requests[1].started_unix_ms, 20);
        assert_eq!(snapshot.recent_usage.totals.requests, 2);
        assert_eq!(snapshot.recent_usage.totals.errors, 1);
        assert_eq!(snapshot.recent_usage.totals.input_tokens, 30);
        assert_eq!(snapshot.recent_usage.totals.output_tokens, 32);
    }
    fn tracker(log: Arc<Mutex<RequestLog>>) -> RequestTracker {
        RequestTracker::new(
            log,
            "chat",
            "tester",
            &CompletionRequest {
                model: "mock/requested".into(),
                stream: true,
                ..CompletionRequest::default()
            },
            "mock",
            "model",
            0,
        )
    }

    #[test]
    fn usage_merge_keeps_known_fields_and_does_not_add_cumulative_frames() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut tracker = tracker(log.clone());
        tracker.observe_usage(&Usage {
            input: Some(10),
            output: Some(3),
            cache_read: None,
            cache_write: None,
            reasoning: None,
        });
        tracker.observe_usage(&Usage {
            input: None,
            output: Some(7),
            cache_read: Some(2),
            cache_write: None,
            reasoning: None,
        });
        tracker.finish("ok", &Usage::default());

        let record = &log.lock().unwrap().snapshot().recent_requests[0];
        assert_eq!(record.usage.input, Some(10));
        assert_eq!(record.usage.output, Some(7));
        assert_eq!(record.usage.cache_read, Some(2));
    }

    #[test]
    fn reask_usage_adds_attempts_but_preserves_unknown_fields() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut tracker = tracker(log.clone());
        tracker.observe_usage(&Usage {
            input: Some(10),
            output: Some(3),
            cache_read: Some(4),
            cache_write: None,
            reasoning: None,
        });
        tracker.begin_reask();
        tracker.observe_usage(&Usage {
            input: None,
            output: Some(7),
            cache_read: None,
            cache_write: Some(5),
            reasoning: None,
        });
        tracker.finish("ok", &Usage::default());

        let record = &log.lock().unwrap().snapshot().recent_requests[0];
        assert_eq!(record.usage.input, Some(10));
        assert_eq!(record.usage.output, Some(10));
        assert_eq!(record.usage.cache_read, Some(4));
        assert_eq!(record.usage.cache_write, Some(5));
    }

    #[test]
    fn fallback_attempt_reset_discards_previous_attempt_usage() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut tracker = tracker(log.clone());
        tracker.observe_usage(&Usage {
            input: Some(10),
            output: Some(3),
            cache_read: Some(4),
            cache_write: Some(5),
            reasoning: None,
        });
        tracker.begin_attempt("backup", "backup-model", 1);
        tracker.observe_usage(&Usage {
            input: Some(20),
            output: Some(6),
            cache_read: None,
            cache_write: None,
            reasoning: None,
        });
        tracker.finish("ok", &Usage::default());

        let record = &log.lock().unwrap().snapshot().recent_requests[0];
        assert_eq!(record.provider, "backup");
        assert_eq!(record.usage.input, Some(20));
        assert_eq!(record.usage.output, Some(6));
        assert_eq!(record.usage.cache_read, None);
        assert_eq!(record.usage.cache_write, None);
    }

    #[test]
    fn sent_effort_names_the_level_a_send_went_at() {
        assert_eq!(sent_effort(None), "");
        assert_eq!(sent_effort(Some(Effort::Off)), "none");
        assert_eq!(sent_effort(Some(Effort::Unspecified)), "");
        assert_eq!(sent_effort(Some(Effort::Low)), "low");
        assert_eq!(sent_effort(Some(Effort::Medium)), "medium");
        assert_eq!(sent_effort(Some(Effort::High)), "high");
        assert_eq!(sent_effort(Some(Effort::XHigh)), "xhigh");
        assert_eq!(sent_effort(Some(Effort::Max)), "max");
    }

    #[test]
    fn tries_keep_every_send_and_load_history_without_them() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut tracker = tracker(log.clone());
        tracker.push_try("primary", "one", 0, "high", 0);
        tracker.begin_attempt("backup", "two", 1);
        tracker.push_try("backup", "two", 1, "low", 340);
        tracker.finish("ok", &Usage::default());

        let record = &log.lock().unwrap().snapshot().recent_requests[0];
        assert_eq!(record.provider, "backup");
        assert_eq!(record.tries.len(), 2);
        assert_eq!(record.tries[0].provider, "primary");
        assert_eq!(record.tries[0].model, "one");
        assert_eq!(record.tries[0].effort, "high");
        assert_eq!(record.tries[0].queued_ms, 0);
        assert_eq!(record.tries[1].key_slot, 1);
        assert_eq!(record.tries[1].effort, "low");
        assert_eq!(record.tries[1].queued_ms, 340);
        // History lines written before tries were kept load without them.
        let old: RequestRecord = serde_json::from_str(
            r#"{"started_unix_ms":1,"client_protocol":"chat","requested_model":"m","provider":"p","upstream_model":"u","key_slot":0,"stream":false,"status":"ok","latency_ms":2,"usage":{}}"#,
        )
        .unwrap();
        assert!(old.tries.is_empty());
        // Lines written before replans were kept load without them too.
        assert_eq!(old.replans, 0);
        assert_eq!(old.replan_waited_ms, 0);
    }

    #[test]
    fn replan_notes_count_rounds_and_wait_and_skip_when_none() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let request = CompletionRequest {
            model: "mock/model".into(),
            ..CompletionRequest::default()
        };
        let mut tracker = RequestTracker::new(log, "chat", "tester", &request, "mock", "model", 0);
        tracker.note_replan(2000);
        tracker.note_replan(4000);
        assert_eq!(tracker.record.replans, 2);
        assert_eq!(tracker.record.replan_waited_ms, 6000);
        let value = serde_json::to_value(&tracker.record).unwrap();
        assert_eq!(value["replans"], 2);
        assert_eq!(value["replan_waited_ms"], 6000);
        // A request whose first round served or stood keeps no trace.
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let fresh = RequestTracker::new(log, "chat", "tester", &request, "mock", "model", 0);
        let value = serde_json::to_value(&fresh.record).unwrap();
        assert!(value.get("replans").is_none());
        assert!(value.get("replan_waited_ms").is_none());
    }

    #[test]
    fn usage_addition_saturates_and_drop_records_once() {
        let max = u64::MAX;
        assert_eq!(add_counter(Some(max), Some(1)), Some(max));
        assert_eq!(
            add_usage(
                &Usage {
                    input: Some(max),
                    ..Usage::default()
                },
                &Usage {
                    input: Some(1),
                    ..Usage::default()
                }
            )
            .input,
            Some(max)
        );

        let log = Arc::new(Mutex::new(RequestLog::default()));
        {
            let mut tracker = tracker(log.clone());
            tracker.observe_usage(&Usage {
                input: Some(1),
                output: None,
                cache_read: None,
                cache_write: None,
                reasoning: None,
            });
            tracker.finish("ok", &Usage::default());
            tracker.finish("upstream_error", &Usage::default());
        }
        let snapshot = log.lock().unwrap().snapshot();
        assert_eq!(snapshot.total_requests, 1);
        assert_eq!(snapshot.recent_requests[0].status, "ok");
        assert_eq!(snapshot.recent_requests[0].usage.input, Some(1));
    }

    #[test]
    fn decode_counts_only_streamed_answers_over_the_window() {
        // A whole reply with no first-token timing tells no speed.
        let mut r = record(1, "ok");
        r.latency_ms = 5000;
        assert!(r.decode().is_none());
        // So does one too short to time, or impossibly fast.
        r.ttft_ms = 100;
        r.latency_ms = 150;
        assert!(r.decode().is_none());
        r.latency_ms = 5000;
        r.usage.output = Some(100_000_000);
        assert!(r.decode().is_none());
        // A streamed reply of 2,000 tokens over 4 s decodes at 500 tok/s.
        r.usage.output = Some(2_000);
        assert_eq!(r.decode(), Some((2_000, 4_900)));
        // A reasoning reply counts only its answer, from the first text.
        r.usage.reasoning = Some(500);
        assert!(r.decode().is_none()); // no first_text timing: untold
        r.first_text_ms = 2_100;
        assert_eq!(r.decode(), Some((1_500, 2_900)));
        // A failed record never counts.
        r.status = "upstream_error".into();
        assert!(r.decode().is_none());
    }

    #[test]
    fn totals_carry_hit_rate_cost_and_speed() {
        let mut log = RequestLog::default();
        let mut a = record(1, "ok");
        a.ttft_ms = 100;
        a.latency_ms = 5_000;
        a.usage.input = Some(1_000);
        a.usage.output = Some(2_000);
        a.usage.cache_read = Some(4_000);
        a.usage.cache_write = Some(1_000);
        a.cost = Some(0.0125);
        log.record(a);
        // An unpriced record still counts tokens and requests.
        let b = record(2, "ok");
        log.record(b);

        let t = log.snapshot().recent_usage.totals;
        assert_eq!(t.cost, 0.0125);
        assert_eq!(t.unpriced, 1);
        assert_eq!(t.upstream_unpriced, 2);
        assert_eq!(t.hit_rate(), Some(4_000.0 / 6_002.0));
        assert_eq!(t.decode_n, 1);
        assert_eq!(t.speed(), Some(2_000.0 / (4_900.0 / 1000.0)));
    }

    #[test]
    fn finish_prices_the_record_at_the_serving_base_url() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut t = tracker(log.clone());
        t.set_base_url("https://api.deepseek.com/v1");
        t.set_route("deepseek", "deepseek-v4-pro", 0);
        t.observe_usage(&Usage {
            input: Some(1_000_000),
            output: Some(1_000_000),
            cache_read: Some(1_000_000),
            cache_write: None,
            reasoning: None,
        });
        t.finish("ok", &Usage::default());

        let record = &log.lock().unwrap().snapshot().recent_requests[0];
        // deepseek-v4-pro: $0.66 in, $1.98 out, $0.022 cache read / Mtok.
        let cost = record.cost.expect("priced");
        assert!((cost - (0.66 + 1.98 + 0.022)).abs() < 1e-6);
        assert!(
            !record.upstream_cost_estimated,
            "the serving host lists this model"
        );
        assert!(
            record.cost_estimated,
            "with no explicit price the sell layer falls back to the listed upstream rate"
        );

        // An unknown host prices nothing.
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut t = tracker(log.clone());
        t.set_base_url("https://relay.example.com/v1");
        t.finish("ok", &Usage::default());
        let record = &log.lock().unwrap().snapshot().recent_requests[0];
        assert!(record.cost.is_none());
    }

    #[test]
    #[cfg(feature = "external")]
    fn pricing_falls_back_to_upstream_when_no_explicit_price_matches() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut t = tracker(log.clone());
        t.set_base_url("https://api.deepseek.com/v1");
        t.set_route("deepseek", "deepseek-v4-pro", 0);
        t.set_pricing(&crate::config::PricingConfig::default());
        t.observe_usage(&Usage {
            input: Some(1_000_000),
            output: Some(1_000_000),
            cache_read: Some(1_000_000),
            cache_write: None,
            reasoning: None,
        });
        t.finish("ok", &Usage::default());

        let record = &log.lock().unwrap().snapshot().recent_requests[0];
        let upstream = record.upstream_cost.expect("upstream priced");
        let billed = record.cost.expect("sell priced");
        // deepseek-v4-pro: $0.66 in, $1.98 out, $0.022 cache read / Mtok.
        assert!((upstream - (0.66 + 1.98 + 0.022)).abs() < 1e-6);
        assert!((billed - upstream).abs() < 1e-6);
        assert!(!record.upstream_cost_estimated);
        assert!(
            record.cost_estimated,
            "the sell price fell back to the upstream list"
        );
    }

    #[test]
    #[cfg(feature = "external")]
    fn explicit_provider_model_price_overrides_upstream() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut t = tracker(log.clone());
        t.set_base_url("https://relay.example.com/v1");
        let mut pricing = crate::config::PricingConfig::default();
        pricing.models.insert(
            "mock/model".into(),
            magpie_router::prices::ModelPrice {
                input: 1.0,
                output: 2.0,
                cache_read: 0.5,
                cache_write: 0.0,
            },
        );
        t.set_pricing(&pricing);
        t.observe_usage(&Usage {
            input: Some(1_000_000),
            output: Some(1_000_000),
            cache_read: Some(1_000_000),
            cache_write: None,
            reasoning: None,
        });
        t.finish("ok", &Usage::default());

        let record = &log.lock().unwrap().snapshot().recent_requests[0];
        assert!(record.upstream_cost.is_none());
        // 1 + 2 + 0.5 at the explicit provider/model sell price.
        assert!((record.cost.expect("priced") - 3.5).abs() < 1e-6);
        assert!(!record.cost_estimated);
    }

    #[test]
    fn a_fallback_upstream_rate_is_marked_estimated() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let mut t = tracker(log.clone());
        // The relay lists no gpt-4o rate; OpenAI's table prices it instead.
        t.set_base_url("https://relay.example.com/v1");
        t.set_route("relay", "gpt-4o", 0);
        t.observe_usage(&Usage {
            input: Some(1_000_000),
            output: Some(1_000_000),
            cache_read: None,
            cache_write: None,
            reasoning: None,
        });
        t.finish("ok", &Usage::default());

        let snapshot = log.lock().unwrap().snapshot();
        let record = &snapshot.recent_requests[0];
        assert!(record.upstream_cost.is_some());
        assert!(
            record.upstream_cost_estimated,
            "the serving host never listed this rate"
        );
        assert!(
            record.cost_estimated,
            "the sell price fell back to an estimate"
        );
        assert!(!record.usage_estimated, "the provider reported its usage");
        let totals = &snapshot.recent_usage.totals;
        assert_eq!(totals.upstream_estimated, 1);
        assert_eq!(totals.estimated, 1);

        let mut user = snapshot;
        user.hide_upstream_costs();
        assert_eq!(user.recent_usage.totals.upstream_estimated, 0);
        assert_eq!(
            user.recent_usage.totals.estimated, 1,
            "our own price estimate stays"
        );
    }

    #[test]
    fn usage_totals_carry_both_cost_layers() {
        let mut log = RequestLog::default();
        let mut a = record(1, "ok");
        a.cost = Some(0.012);
        a.upstream_cost = Some(0.010);
        log.record(a);
        let mut b = record(2, "ok");
        b.cost = Some(0.030);
        b.upstream_cost = Some(0.025);
        log.record(b);

        let t = log.snapshot().recent_usage.totals;
        assert!((t.cost - 0.042).abs() < 1e-9);
        assert!((t.upstream_cost - 0.035).abs() < 1e-9);
    }

    #[test]
    fn db_batch_writer_flushes_all_records_under_burst() {
        let path = db_path("db-burst");
        let mut log = RequestLog::open_db(&path).unwrap();
        for i in 0..600u64 {
            log.record(record(i, "ok"));
        }
        log.flush();

        let store = Store::open(&path).unwrap();
        let rows = store.load_recent(1000).unwrap();
        assert_eq!(rows.len(), 600);
        assert_eq!(rows[0]["started_unix_ms"], 0);
        assert_eq!(rows[599]["started_unix_ms"], 599);
        drop(store);
        drop(log);

        for suffix in ["", "-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let _ = fs::remove_file(PathBuf::from(sidecar));
        }
    }

    #[test]
    fn local_prefix_cache_estimates_cache_read_when_upstream_omits_it() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let sys_text = "Rule ".repeat(300);

        let mut req1 = CompletionRequest {
            model: "qwen/Qwen3.8-27B".into(),
            system: vec![Part::text(sys_text.clone())],
            messages: vec![magpie_core::ir::Message {
                role: Role::User,
                parts: vec![Part::text("Turn one question")],
            }],
            ..CompletionRequest::default()
        };
        let mut t1 = RequestTracker::new(
            log.clone(),
            "chat",
            "tester",
            &req1,
            "qwen",
            "Qwen3.8-27B",
            0,
        );
        t1.set_prompt_fingerprint(PromptFingerprint::from_request(&req1));
        t1.finish(
            "ok",
            &Usage {
                input: Some(400),
                output: Some(20),
                ..Usage::default()
            },
        );

        req1.messages.push(magpie_core::ir::Message {
            role: Role::Assistant,
            parts: vec![Part::text("Turn one answer")],
        });
        req1.messages.push(magpie_core::ir::Message {
            role: Role::User,
            parts: vec![Part::text("Turn two question")],
        });
        let mut t2 = RequestTracker::new(
            log.clone(),
            "chat",
            "tester",
            &req1,
            "qwen",
            "Qwen3.8-27B",
            0,
        );
        t2.set_prompt_fingerprint(PromptFingerprint::from_request(&req1));
        t2.finish(
            "ok",
            &Usage {
                input: Some(420),
                output: Some(20),
                ..Usage::default()
            },
        );

        let mut t3 = RequestTracker::new(
            log.clone(),
            "chat",
            "tester",
            &req1,
            "qwen",
            "Qwen3.8-27B",
            0,
        );
        t3.set_prompt_fingerprint(PromptFingerprint::from_request(&req1));
        t3.finish(
            "ok",
            &Usage {
                input: Some(343),
                output: Some(20),
                cache_read: Some(77),
                ..Usage::default()
            },
        );

        let snap = log.lock().unwrap().snapshot();
        assert_eq!(snap.recent_requests[0].usage.cache_read, None);
        let r2_cache = snap.recent_requests[1]
            .usage
            .cache_read
            .expect("turn 2 estimated cache");
        assert!(r2_cache > 0);
        assert_eq!(snap.recent_requests[1].usage.input.unwrap() + r2_cache, 420);
        assert_eq!(snap.recent_requests[2].usage.cache_read, Some(77));
        assert_eq!(snap.recent_requests[2].usage.input, Some(343));
    }

    #[test]
    fn stream_delta_fallback_populates_output_tokens_and_decode_speed() {
        let log = Arc::new(Mutex::new(RequestLog::default()));
        let req = CompletionRequest {
            model: "qwen/Qwen3.8-27B".into(),
            stream: true,
            messages: vec![magpie_core::ir::Message {
                role: Role::User,
                parts: vec![Part::text("Say hello in detail")],
            }],
            ..CompletionRequest::default()
        };
        let mut t = RequestTracker::new(
            log.clone(),
            "chat",
            "tester",
            &req,
            "qwen",
            "Qwen3.8-27B",
            0,
        );
        t.set_prompt_fingerprint(PromptFingerprint::from_request(&req));
        t.first_bytes();
        std::thread::sleep(Duration::from_millis(120));
        t.observe_stream_delta("你好世界，这是一段用于测试流式输出估算的回复文本。");
        t.first_answer_text();
        std::thread::sleep(Duration::from_millis(150));
        t.observe_stream_delta("Hello world from streamed fallback estimation!");
        t.finish("ok", &Usage::default());

        let snap = log.lock().unwrap().snapshot();
        let rec = &snap.recent_requests[0];
        assert!(rec.usage.input.unwrap_or(0) > 0);
        assert!(rec.usage.output.unwrap_or(0) > 0);
        assert!(rec.ttft_ms >= 100);
        assert!(rec.decode().is_some());
    }
}
