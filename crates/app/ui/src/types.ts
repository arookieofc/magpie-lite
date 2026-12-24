// Shapes the console reads from the gateway, mirrored on the serde
// snapshot structs in crates/router/src/config.rs and the accounting
// records in crates/gateway/src/usage.rs. Optionals mark fields serde
// skips or that arrive only when their feature is configured.

export interface UsageSnapshot {
  input?: number;
  output?: number;
  cache_read?: number;
  cache_write?: number;
  reasoning?: number;
}

export interface TryRecord {
  provider: string;
  model: string;
  key_slot: number;
  effort?: string;
  queued_ms?: number;
  status?: string;
  ms?: number;
  first_ms?: number;
  rest_ms?: number;
}

export interface Classified {
  intent?: string;
  intents?: string[];
  effort?: string;
  error?: string;
  cached?: boolean;
  fallback?: string;
}

export interface RuleTrace {
  rule?: number;
  use?: string;
  then?: string[];
}

export interface RequestRecord {
  seq?: number;
  started_unix_ms: number;
  client_protocol: string;
  /** The named token that sent the request, when known. */
  principal?: string;
  api_key_name?: string;
  requested_model: string;
  provider: string;
  upstream_model: string;
  key_slot: number;
  tries?: TryRecord[];
  replans?: number;
  replan_waited_ms?: number;
  stream: boolean;
  status: string;
  rejected?: boolean;
  error?: string;
  latency_ms: number;
  ttft_ms?: number;
  first_text_ms?: number;
  usage: UsageSnapshot;
  classified?: Classified;
  rule?: RuleTrace;
  cost?: number;
  upstream_cost?: number;
  usage_estimated?: boolean;
  cost_estimated?: boolean;
  upstream_cost_estimated?: boolean;
}

export interface KeyStats {
  attempts: number;
  successes: number;
  errors: number;
}

export interface RecentUsageStats {
  requests: number;
  errors: number;
  requests_with_usage: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  total_latency_ms: number;
  average_latency_ms?: number;
  reasoning_tokens?: number;
  cost?: number;
  upstream_cost?: number;
  upstream_unpriced?: number;
  estimated?: number;
  upstream_estimated?: number;
  unpriced?: number;
  decode_n?: number;
  decode_ms?: number;
  decode_out?: number;
}

export interface RecentUsageSummary {
  totals: RecentUsageStats;
  by_provider: Record<string, RecentUsageStats>;
  /** What the agent asked for; what users see. */
  by_model: Record<string, RecentUsageStats>;
  /** Admin audit layer: the route that actually served, `provider/model`. */
  by_route?: Record<string, RecentUsageStats>;
  /** Admin audit layer: usage per named token. */
  by_principal?: Record<string, RecentUsageStats>;
  by_api_key?: Record<string, RecentUsageStats>;
}

export interface ProviderStats {
  requests: number;
  errors: number;
  input_tokens: number;
  output_tokens: number;
  keys: Record<string, KeyStats>;
}

export interface LaneSnapshot {
  who: string;
  busy: number;
  waiting: number;
  limit: number;
}

export interface RpmSnapshot {
  who: string;
  used: number;
}

export interface ClassifierStatus {
  model: string;
  error?: string;
  at_unix_ms?: number;
}

export interface Stats {
  admin?: boolean;
  total_requests: number;
  errors: number;
  providers: Record<string, ProviderStats>;
  key_cooldowns: Record<
    string,
    { slot: number; until_unix_ms: number; remaining_ms?: number; reason?: string }[]
  >;
  lanes?: LaneSnapshot[];
  rpm?: RpmSnapshot[];
  recent_usage: RecentUsageSummary;
  recent_requests: RequestRecord[];
  next_offset?: number;
  classifier_status: ClassifierStatus[];
}

export interface ModelInfo {
  id: string;
  owned_by?: string;
}

export interface ModelsResponse {
  data: ModelInfo[];
}

export interface ProviderCapabilities {
  supported_protocols?: string[];
  streaming?: boolean | null;
  tools?: boolean | null;
  vision?: boolean | null;
}

export interface ProviderConfig {
  id: string;
  name: string;
  protocol: string;
  capabilities?: ProviderCapabilities;
  base_url: string;
  models: string[];
  embeddings?: string[];
  rerankers?: string[];
  ocrs?: string[];
  images?: string[];
  path_template?: string;
  auth_header?: string;
  auth_prefix?: string | null;
  extra_headers?: Record<string, string>;
  tls_ca_cert?: string;
  tls_insecure_skip_verify?: boolean;
  tls_server_name?: string;
  host_header?: string;
  contexts?: Record<string, number>;
  outputs?: Record<string, number>;
  free_models?: string[];
  key_count: number;
  credential_count: number;
  key_cooldown_override_ms?: number | null;
  key_cooldown_ms: number;
  routing: string;
  weights?: number[];
  affinity: string;
  max_concurrency?: number | null;
  key_limits?: number[];
  pin_upstream?: boolean;
  max_rpm?: number | null;
  queue_limit?: number | null;
  queue_wait_s?: number | null;
  icon?: string;
}

export interface RuleTime {
  from: string;
  to: string;
  days?: string[];
}

export interface RoutingRule {
  use?: string;
  pause?: boolean;
  tokens?: number;
  effort?: string;
  useEffort?: string;
  agents?: string[];
  intent?: string;
  time?: RuleTime;
  folders?: string[];
  exceptFolders?: string[];
  images?: boolean;
  compact?: boolean;
}

export interface GroupConfig {
  id: string;
  name: string;
  routes: string[];
  rules?: RoutingRule[];
  classifier?: string;
  effort?: string;
  levels?: string[];
  pick?: string;
  weights?: number[];
  free?: boolean[];
  routing: string;
  auto?: boolean;
  hidden?: boolean;
  first_token_timeout_ms?: number;
  affinity: string;
  patience_s?: number | null;
}

export interface Config {
  revision: number;
  port: number;
  default_provider: string;
  key_cooldown_ms: number;
  providers: ProviderConfig[];
  groups: GroupConfig[];
  no_auto_groups: boolean;
  vision?: string | null;
  pricing?: PricingConfig;
  tokens?: TokenEntry[];
  accounts?: AccountEntry[];
}

// One named caller the admin can hand out: identity and role, no secret.
export interface TokenEntry {
  name: string;
  role: "admin" | "user";
  // The user group whose sell-price multiplier applies; empty means none.
  group?: string;
  account?: string;
}

// A password login account: identity and role, never a password or hash.
export interface AccountEntry {
  name: string;
  role: "admin" | "user";
  // The user group whose sell-price multiplier applies; empty means none.
  group?: string;
}

export interface ModelPrice {
  input: number;
  output: number;
  cache_read?: number;
  cache_write?: number;
}

export interface PricePeriod {
  start: string;
  end: string;
  input: number;
  output: number;
  cache_read?: number;
  cache_write?: number;
}

export interface PricingConfig {
  models?: Record<string, ModelPrice>;
  // Sell-price multipliers by user group; a caller with no entry pays 1.0.
  group_multipliers?: Record<string, number>;
  time_of_use?: {
    models: Record<string, PricePeriod[]>;
  };
}

// GET /auth/me: the caller behind the current token.
export interface Me {
  name: string;
  role: "admin" | "user";
  group?: string;
  account_session?: boolean;
  permissions: string[];
}

// One tile of the Add sheet, served by GET /config/presets.
export interface VendorPreset {
  id: string;
  name: string;
  short?: string;
  kind: "partner" | "vendor" | "relay" | "local";
  protocol: string;
  chat?: string;
  responses?: string;
  anthropic?: string;
  gemini?: string;
  note?: string;
  pair?: string;
  icon?: string | null;
  keys_url?: string;
  website?: string;
}

export interface TraceResponse {
  seq: number;
  routes: RequestRecord[];
  totals: { requests: number; errors: number; rerouted: number };
  now: number;
}

export const DEFAULT_GROUP_IDS = new Set(["llm", "embedding", "rerank", "ocr", "image"]);
export const RETRIEVAL_GROUP_IDS = new Set(["embedding", "rerank", "ocr", "image"]);

export function groupRef(group: { id: string; auto?: boolean; name?: string }): string {
  if (!DEFAULT_GROUP_IDS.has(group.id) && group.auto && group.name) return `auto/${group.name}`;
  return `group/${group.id}`;
}
