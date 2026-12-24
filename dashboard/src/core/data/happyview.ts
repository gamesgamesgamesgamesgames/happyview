import { AdminApiError, kindForStatus, lexiconQueryString, listQueryString, SPACE_IDENTITY_UNAVAILABLE, type AdminApi, type BackfillCollection, type SpaceIdentityActions, type IdentityMode, type IdentitySetup, type LexiconQuery, type ListPage, type ListPageQuery, type PlanLimit } from "./api";
import { safeUrl } from "../safeUrl";
import { handlerSlots, scriptId, splitScriptId } from "./handlers";
import { nsidAuthority } from "./nsid";
import { acceptanceBody, disposalQuery, originBody, previewedBody, toCatalogue, toInstalled, toPreview, toSettings, type WireCatalogue, type WirePlugin, type WirePreview, type WireSetting } from "./plugins";
import type {
  AccessGrant,
  GrantScope,
  Space,
  SpaceAppAccess,
  SpaceRecord,
  SpaceRule,
  CodemodResult,
  MetricsStep,
  EventPurgeFilter,
  CallerBudgets,
  DeclarationFile,
  TelemetrySettings,
  UpdateStatus,
  DatabaseStatus,
  FeatureFlag,
  InstanceDomain,
  InstanceSetting,
  LinkedRepo,
  OAuthKey,
  ClientSecret,
  KeyRotation,
  SigningKeyStatus,
  IndexedRecord,
  BackfillInfo,
  DeadLetter,
  HookStats,
  Job,
  JobSchedule,
  LexiconDetail,
  LexiconSettingsPatch,
  LexiconSource,
  LexiconSummary,
  LexiconType,
  LogEvent,
  Publication,
  Resolution,
  PublishStatus,
  ScriptStats,
  ScriptSummary,
  ServiceAccess,
  ServiceEntry,
  SpaceHandoffStatus,
  SpaceIdentity,
  ValidationIssue,
  ProjectEdit,
  RateLimit,
  JobProgress,
  ApiClient,
  AdminApiKey,
  Series,
  SeriesQuery,
} from "./types";
import { filtersRecords, jobMatches, recordMatches } from "./types";

/**
 * An adapter over a HappyView instance's admin API
 * (docs: api-reference/admin/ in the happyview repo).
 *
 * It takes a `send` rather than credentials, because how a request reaches
 * the instance is the host's business. HappyProto sends each one with a
 * provisioner-signed management ticket (src/instance/instanceApi.ts); a
 * stock HappyView dashboard would send its own session. `send` resolves with
 * the instance's response, whatever its status, and throws an AdminApiError
 * when there is no response to give.
 */

export type RawBody = { bytes: Uint8Array; contentType: string };

/** `file` as a one-part multipart upload under `name`, with its boundary in the content type. */
export async function multipart(name: string, file: Blob): Promise<RawBody> {
  const boundary = `hv-${crypto.randomUUID()}`;
  const head = `--${boundary}\r\nContent-Disposition: form-data; name="${name}"; filename="${name}"\r\nContent-Type: ${file.type || "application/octet-stream"}\r\n\r\n`;
  const bytes = new Uint8Array(await new Blob([head, file, `\r\n--${boundary}--\r\n`]).arrayBuffer());
  return { bytes, contentType: `multipart/form-data; boundary=${boundary}` };
}

export type AdminRequest = {
  method: string;
  /** Starts with `/`, no query. */
  path: string;
  query?: URLSearchParams;
  json?: unknown;
  /** A body other than JSON, such as a file upload. */
  body?: RawBody;
  /**
   * The browser's HTTP cache mode. "no-cache" revalidates what it holds: the browser sends the
   * stored ETag as If-None-Match itself and turns a 304 into the stored answer. HappyView's CORS
   * lets a page send neither If-None-Match nor read ETag, so a send can't do this by hand.
   */
  cache?: RequestCache;
};

export type HappyViewAdapterOptions = {
  send: (request: AdminRequest) => Promise<Response>;
  /** The instance's default token cost. The admin API doesn't expose it outside settings. */
  defaultTokenCost?: number;
  /**
   * Whether this instance lets a browser change publishing rules. Rule edits
   * are a PATCH, which HappyView's CORS allowed only from the release the
   * host checks for; older instances refuse the preflight.
   */
  ruleEdits?: boolean;
  /** Whether this instance has the per-lexicon rate-limit switch (`rate_limited`). */
  rateLimitToggle?: boolean;
  /**
   * A hosting platform runs this instance (PLATFORM_API_KEY_HASH), so only
   * it can add, remove or promote a domain.
   */
  platformManaged?: boolean;
  /**
   * Shares one read of the public /config across adapters made for the same
   * instance, so a host that rebuilds its adapter doesn't ask again.
   */
  configCache?: { read: Promise<unknown> | null };
  /** Whether this instance's release has `require_space_consent` on API clients (happyview#547). */
  spaceConsent?: boolean;
  /** Whether an API client's rate limit can be turned off (`rate_limit_enabled`, happyview#582). */
  rateLimitOff?: boolean;
  /** The instance takes the identity-mode steps from a ticket (IDENTITY_MODES_SINCE). */
  identityModes?: boolean;
  /** Where to sign in again to confirm a space identity action. Turns the `spaceIdentity` capability on. */
  reauthSignIn?: (action: string, returnTo: string) => Promise<string>;
  /** How long the list waits for slow extras (DNS lookups, record counts) before going on without them. */
  extrasTimeoutMs?: number;
  /** Plan limits the host already knows, so a page can show them before any refusal names them. */
  planLimits?: PlanLimit[];
};

type WireLexicon = {
  id: string;
  /** With `counts=true` (happyview#610), on record lexicons. */
  record_count?: number;
  revision: number;
  lexicon_type: string;
  backfill?: boolean;
  indexed?: boolean;
  layer?: LexiconSource;
  source?: LexiconSource;
  path?: string | null;
  created_at: string | null;
  updated_at: string | null;
  lexicon_json?: unknown;
  token_cost?: number | null;
  /** Absent on releases before the per-lexicon switch. */
  rate_limited?: boolean;
  /** The instance's own happyview.toml declares it: deleting it is refused. */
  declared?: boolean;
  /** HAP-548: absent on older releases. */
  locked?: boolean;
  edited_since_deploy?: { at: string; by: string } | null;
  plugin_id?: string;
  plugin_dropped_at?: string;
  last_fetched_at?: string | null;
  authority_did?: string | null;
  shadows_stored?: boolean;
};

type WireScript = {
  id: string;
  script_type: string;
  body?: string;
  description: string | null;
  layer?: "project" | "manual";
  path?: string | null;
  updated_at: string | null;
  runnable?: boolean;
  locked?: boolean;
  edited_since_deploy?: { at: string; by: string } | null;
  needs_migration?: string[];
  module?: { module: string; path: string; handler: string; hash: string } | null;
  recreatable?: boolean;
  shadows_stored?: boolean;
};

type WireMetricRow = {
  trigger: string;
  runs: number;
  outcomes: Record<string, number>;
  wall_ms: { mean: number | null };
  memory_peak_bytes: { max: number | null };
};

type WirePublishingLexicon = {
  nsid: string;
  rule_id: string | null;
  rule_pattern: string | null;
  auto_publish: boolean;
  target: { did?: string | null; handle?: string | null; unavailable_reason?: string | null; can_unpublish?: boolean } | null;
  status: PublishStatus;
  publication: { did?: string | null; published_at: string | null; last_error?: string | null; last_attempt_at?: string | null } | null;
};

type WireProgressSummary = {
  processed?: number | null;
  total?: number | null;
  unit?: string | null;
  stage?: string | null;
  records_seen?: number | null;
  records_written?: number | null;
  rate_per_s?: number | null;
  eta_s?: number | null;
  total_is_estimate?: boolean;
};

const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : null);

/** HappyView's progress summary, typed; null when it reports nothing to chart. */
export function toJobProgress(s: WireProgressSummary | null | undefined): JobProgress | null {
  if (!s || typeof s !== "object") return null;
  return worthShowing({
    processed: num(s.processed),
    total: num(s.total),
    unit: typeof s.unit === "string" && s.unit ? s.unit : "items",
    stage: typeof s.stage === "string" && s.stage ? s.stage : null,
    recordsSeen: num(s.records_seen),
    recordsWritten: num(s.records_written),
    ratePerS: num(s.rate_per_s),
    etaS: num(s.eta_s),
    totalIsEstimate: s.total_is_estimate === true,
  });
}

/** A summary with nothing in it (a pending job, say) is none: the raw progress shows instead (review, Dec 2). */
function worthShowing(summary: JobProgress): JobProgress | null {
  const { unit: _unit, totalIsEstimate: _estimate, ...facts } = summary;
  return Object.values(facts).some((v) => v !== null) ? summary : null;
}

type WireJob = {
  id: string;
  job_type: string;
  status: string;
  input: unknown;
  progress: unknown;
  progress_summary?: WireProgressSummary | null;
  result: unknown;
  error: string | null;
  created_by: string;
  attempt: number;
  started_at: string | null;
  completed_at: string | null;
  created_at: string;
  retries?: number;
  max_retries?: number;
  /** Epoch milliseconds. */
  not_before?: number | null;
  schedule_id?: string | null;
};

/**
 * A backfill, from HappyView's own backfill routes (GET /admin/backfill/status).
 * Backfills aren't in /admin/jobs: they're kept, listed and controlled apart.
 */
type WireBackfill = {
  id: string;
  collection: string | null;
  did: string | null;
  scope: string;
  source?: string;
  status: string;
  stage: string;
  total_repos: number | null;
  resolved_repos?: number | null;
  processed_repos: number | null;
  total_records: number | null;
  /** hv#620: what's counted (null: repos), and whether the total is an estimate. */
  progress_unit?: string | null;
  total_is_estimate?: boolean;
  error: string | null;
  started_at: string | null;
  completed_at: string | null;
  created_at: string;
  hooks?: WireHooks | null;
  /** The hook stats kept with the job when it ended. */
  hook_stats?: WireHooks | null;
  note?: string | null;
  discovery_complete?: boolean;
  discovery_unfinished?: { collection: string; relay_cursor?: string | null }[];
  recent_completions_limit?: number | null;
  replay?: { after_seq?: number; through_seq?: number | null; tip_seq?: number | null; bytes?: number; blocks_failed?: number } | null;
  rate_limited?: number;
};

type WireHooks = {
  done?: number;
  failed?: number;
  timeouts?: number;
  dead_lettered?: number;
  rate_per_s?: number;
  avg_rate_per_s?: number;
  eta_s?: number | null;
  script_share?: number | null;
};

const count = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0);

/** A backfill's hook stats, or null when it carries none. */
export function toHooks(w: WireHooks | null | undefined): HookStats | null {
  if (!w || typeof w !== "object" || typeof w.done !== "number") return null;
  return {
    done: w.done,
    failed: count(w.failed),
    timeouts: count(w.timeouts),
    deadLettered: count(w.dead_lettered),
    ratePerS: count(w.rate_per_s),
    avgRatePerS: count(w.avg_rate_per_s),
    etaS: num(w.eta_s),
    scriptShare: num(w.script_share),
  };
}

/** A backfill's own record, typed. */
export function toBackfillInfo(b: WireBackfill): BackfillInfo {
  return {
    collection: b.collection,
    did: b.did,
    scope: b.scope,
    source: b.source ?? "auto",
    stage: b.stage,
    totalRepos: num(b.total_repos),
    resolvedRepos: num(b.resolved_repos),
    processedRepos: num(b.processed_repos),
    totalRecords: num(b.total_records),
    discoveryComplete: b.discovery_complete !== false,
    discoveryUnfinished: (b.discovery_unfinished ?? []).map((d) => ({ collection: d.collection, relayCursor: d.relay_cursor ?? null })),
    recentCompletionsLimit: num(b.recent_completions_limit),
    note: b.note ?? null,
    replay: b.replay
      ? { afterSeq: count(b.replay.after_seq), throughSeq: num(b.replay.through_seq), tipSeq: num(b.replay.tip_seq), bytes: count(b.replay.bytes), blocksFailed: count(b.replay.blocks_failed) }
      : null,
    hooks: toHooks(b.hooks) ?? toHooks(b.hook_stats),
    rateLimited: count(b.rate_limited),
  };
}

/** A backfill as a job: its progress is repos processed against repos found. */
export const backfillToJob = (b: WireBackfill): Job => ({
  id: b.id,
  type: "happyview.backfill",
  status: b.status,
  input: { collection: b.collection ?? undefined, did: b.did ?? undefined, scope: b.scope, source: b.source },
  progress: {
    ...(typeof b.processed_repos === "number" ? { processed: b.processed_repos } : {}),
    ...(typeof b.total_repos === "number" ? { total: b.total_repos } : {}),
    unit: b.progress_unit ?? "repos",
    ...(b.total_is_estimate ? { total_is_estimate: true } : {}),
    stage: b.stage,
    ...(typeof b.total_records === "number" ? { records: b.total_records } : {}),
    ...(typeof b.hooks?.rate_per_s === "number" ? { rate_per_s: b.hooks.rate_per_s } : {}),
  },
  summary: worthShowing({
    processed: typeof b.processed_repos === "number" ? b.processed_repos : null,
    total: typeof b.total_repos === "number" ? b.total_repos : null,
    unit: b.progress_unit ?? "repos",
    stage: b.stage || null,
    recordsSeen: typeof b.total_records === "number" ? b.total_records : null,
    recordsWritten: null,
    ratePerS: typeof b.hooks?.rate_per_s === "number" ? b.hooks.rate_per_s : null,
    etaS: null,
    totalIsEstimate: b.total_is_estimate === true,
  }),
  result: b.note ? { note: b.note } : null,
  error: b.error,
  createdBy: "",
  attempt: 1,
  createdAt: instant(b.created_at),
  startedAt: instant(b.started_at),
  completedAt: instant(b.completed_at),
  backfill: toBackfillInfo(b),
});

const toJob = (j: WireJob): Job => ({
  id: j.id,
  type: j.job_type,
  status: j.status,
  input: j.input,
  progress: j.progress,
  summary: toJobProgress(j.progress_summary),
  result: j.result,
  error: j.error,
  createdBy: j.created_by,
  attempt: j.attempt,
  createdAt: instant(j.created_at),
  startedAt: instant(j.started_at),
  completedAt: instant(j.completed_at),
  retries: j.retries ?? 0,
  maxRetries: j.max_retries ?? 0,
  notBefore: typeof j.not_before === "number" ? new Date(j.not_before).toISOString() : null,
  scheduleId: j.schedule_id ?? null,
});

type WireDeadLetter = {
  id: string;
  lexicon_id?: string | null;
  uri?: string | null;
  did?: string | null;
  collection?: string | null;
  action: string;
  error: string;
  attempts: number;
  created_at: string;
  resolved_at?: string | null;
  plugin_id?: string | null;
};

/** HappyView answers "" for what a dead letter doesn't have. */
const present = (value: string | null | undefined) => (value ? value : null);

export const toDeadLetter = (d: WireDeadLetter): DeadLetter => ({
  id: d.id,
  lexicon: present(d.lexicon_id),
  uri: present(d.uri),
  did: present(d.did),
  collection: present(d.collection),
  action: d.action,
  error: d.error,
  attempts: d.attempts,
  createdAt: instant(d.created_at),
  resolvedAt: instant(d.resolved_at) ?? undefined,
  pluginId: present(d.plugin_id),
});

type WireSchedule = {
  id: string;
  job_type: string;
  cron: string | null;
  interval_secs: number | null;
  input: unknown;
  enabled: boolean;
  missed: string;
  max_retries: number;
  backoff_ms: number | null;
  next_run_at: number;
  last_job_id: string | null;
  last_run_at: number | null;
  created_by: string;
  created_at: string;
  source: string;
};

export const toSchedule = (w: WireSchedule): JobSchedule => ({
  id: w.id,
  jobType: w.job_type,
  cron: w.cron,
  intervalSecs: w.interval_secs,
  input: w.input,
  enabled: w.enabled,
  missed: w.missed === "skip" ? "skip" : "run_once",
  maxRetries: w.max_retries,
  backoffMs: w.backoff_ms,
  nextRunAt: new Date(w.next_run_at).toISOString(),
  lastJobId: w.last_job_id,
  lastRunAt: typeof w.last_run_at === "number" ? new Date(w.last_run_at).toISOString() : null,
  createdBy: w.created_by,
  createdAt: instant(w.created_at),
  source: w.source === "project" || w.source === "cache" ? w.source : "admin",
});

type WireEvent = {
  id: string;
  event_type: string;
  severity: string;
  actor_did?: string | null;
  subject?: string | null;
  detail?: unknown;
  created_at: string;
};

const toEvent = (e: WireEvent): LogEvent => ({
  id: e.id,
  type: e.event_type,
  severity: e.severity,
  actorDid: e.actor_did ?? null,
  subject: e.subject ?? null,
  detail: e.detail ?? null,
  createdAt: instant(e.created_at),
});

type WireApiClient = {
  id: string;
  client_key: string;
  name: string;
  client_id_url: string;
  client_uri: string;
  scopes: string;
  rate_limit_capacity?: number | null;
  rate_limit_refill_rate?: number | null;
  rate_limit_enabled?: boolean;
  /** The state to show (happyview#582); with "off" the values may be a previous custom limit. */
  rate_limit_mode?: "default" | "custom" | "off";
  redirect_uris?: string[];
  client_type?: string;
  is_active: boolean;
  created_at: string;
  require_space_consent?: boolean;
  allowed_origins?: string[] | null;
  owner_did?: string | null;
  parent_client_id?: string | null;
};

type WireSecret = { id: string; label: string; created_at: string; last_used_at: string | null; revoked_at: string | null };
type WireSigningKey = { kid: string; status: SigningKeyStatus; created_at: string; activates_at: string | null; session_count: number };
type WireRotation = { kid: string; status: KeyRotation["status"]; activates_at: string | null; orphaned_sessions: number };

/**
 * A rate limit as HappyView takes it (happyview#582). Custom sends both
 * values and the default clears them. Off sends only the switch, so the
 * client's own values stay on the instance for a later switch back. The
 * switch is sent only where the release has it: elsewhere a client is
 * always limited.
 */
export function rateLimitBody(limit: RateLimit, canTurnOff: boolean): Record<string, unknown> {
  if (limit.mode === "off") return { rate_limit_enabled: false };
  const custom = limit.mode === "custom";
  return {
    ...(canTurnOff ? { rate_limit_enabled: true } : {}),
    rate_limit_capacity: custom ? limit.capacity : null,
    rate_limit_refill_rate: custom ? limit.refill : null,
  };
}

type WireRule = { $type?: string; managingApp?: string };

type WireSpace = {
  id: string;
  uri: string;
  did?: string;
  authority_did?: string;
  type: string;
  skey: string;
  display_name: string | null;
  description: string | null;
  creator_did: string;
  read_policy?: WireRule;
  write_policy?: WireRule;
  app_access?: { $type?: string; allowed?: string[] };
  created_at: string;
  updated_at: string;
};

const SIMPLESPACE = "com.atproto.simplespace.defs#";

export function toSpaceRule(rule: WireRule | undefined): SpaceRule {
  const type = rule?.$type ?? "";
  if (type === `${SIMPLESPACE}publicPolicy`) return { kind: "public" };
  if (type === `${SIMPLESPACE}memberListPolicy`) return { kind: "members" };
  if (type === `${SIMPLESPACE}managingAppPolicy` && rule?.managingApp) return { kind: "app", app: rule.managingApp };
  return { kind: "other", type };
}

function toAppAccess(access: WireSpace["app_access"]): SpaceAppAccess {
  const type = access?.$type ?? "";
  if (type === `${SIMPLESPACE}open`) return { kind: "open" };
  if (type === `${SIMPLESPACE}allowList`) return { kind: "allow-list", allowed: access?.allowed ?? [] };
  return { kind: "other", type };
}

const toSpace = (sp: WireSpace): Space => ({
  id: sp.id,
  uri: sp.uri,
  did: sp.did ?? "",
  authorityDid: sp.authority_did ?? "",
  type: sp.type,
  key: sp.skey,
  name: sp.display_name,
  description: sp.description,
  creatorDid: sp.creator_did,
  readPolicy: toSpaceRule(sp.read_policy),
  writePolicy: toSpaceRule(sp.write_policy),
  appAccess: toAppAccess(sp.app_access),
  createdAt: instant(sp.created_at),
  updatedAt: instant(sp.updated_at),
});

type WireGrant = { id: string; user_did: string; scope: GrantScope; target: string; reason: string; created_at: string; expires_at: string };
const toGrant = (g: WireGrant): AccessGrant => ({ id: g.id, userDid: g.user_did, scope: g.scope, target: g.target, reason: g.reason, createdAt: instant(g.created_at), expiresAt: instant(g.expires_at) });

type WireSpaceRecord = { uri: string; did: string; collection: string; rkey: string; cid: string; indexed_at: string; record: unknown };
const toSpaceRecord = (r: WireSpaceRecord): SpaceRecord => ({ uri: r.uri, did: r.did, collection: r.collection, rkey: r.rkey, cid: r.cid, indexedAt: instant(r.indexed_at), value: r.record });

type WireRetiredSpace = { id: string; uri: string; spaceType: string; skey: string; creatorDid: string; readPolicy: WireRule; writePolicy: WireRule; appAccess?: { allowed?: string[] } };

type WireDns = { authority: string; did: string | null; error: string | null };

/**
 * A timestamp as an ISO instant. HappyView sends some columns as SQL-style
 * UTC with no zone ("2026-12-01 15:37:20"), which browsers read as local
 * time; those get their T and Z. Anything else passes through.
 */
const NAIVE_UTC = /^\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}:\d{2}(\.\d+)?$/;
export function instant<T extends string | null | undefined>(value: T): T extends string ? string : T {
  return (typeof value === "string" && NAIVE_UTC.test(value) ? `${value.replace(" ", "T")}Z` : value) as T extends string ? string : T;
}

/**
 * A LimitReached refusal's limit and its upgrade action. The action is kept
 * only with an https URL and a label: it's the instance's own link, shown as
 * given.
 */
export function toPlanLimit(wire: { limit?: unknown; max?: unknown; current?: unknown; actionUrl?: unknown; actionLabel?: unknown }): PlanLimit | undefined {
  if (typeof wire.limit !== "string" || wire.limit === "") return undefined;
  const url = typeof wire.actionUrl === "string" ? safeUrl(wire.actionUrl) : null;
  const label = typeof wire.actionLabel === "string" ? wire.actionLabel.trim() : "";
  return {
    limit: wire.limit,
    max: typeof wire.max === "number" ? wire.max : undefined,
    current: typeof wire.current === "number" ? wire.current : undefined,
    action: url && label ? { url, label } : undefined,
  };
}

/** HappyView's access modes are `all` and `specific`; anything newer reads as unknown. */
const asAccess = (value: string): ServiceAccess => (value === "all" || value === "specific" ? value : "unknown");

const LEXICON_TYPES = new Set<LexiconType>(["record", "query", "procedure", "subscription", "space"]);
const asType = (value: string): LexiconType => (LEXICON_TYPES.has(value as LexiconType) ? (value as LexiconType) : "definitions");

type WireDomain = { id: string; url: string; is_primary: boolean; created_at: string; updated_at: string };
const toDomain = (d: WireDomain): InstanceDomain => ({ id: d.id, url: d.url, primary: d.is_primary, createdAt: instant(d.created_at), updatedAt: instant(d.updated_at) });

type WireLinkedRepo = {
  id: string;
  did: string | null;
  handle: string | null;
  reason: string | null;
  scopes: string;
  status: string;
  last_error: string | null;
  last_refreshed_at: string | null;
  authorized_at: string | null;
  created_by: string;
  created_at: string;
};
const toLinkedRepo = (r: WireLinkedRepo): LinkedRepo => ({
  id: r.id,
  did: r.did,
  handle: r.handle,
  reason: r.reason,
  scopes: r.scopes,
  status: r.status,
  lastError: r.last_error,
  lastRefreshedAt: instant(r.last_refreshed_at),
  authorizedAt: instant(r.authorized_at),
  createdBy: r.created_by,
  createdAt: instant(r.created_at),
});

type WireDatabaseStatus = {
  backend: string;
  disk: { db_bytes: number; wal_bytes: number; db_fs_free: number | null; temp_fs_free: number | null; same_filesystem: boolean; db_path: string; temp_path: string } | null;
  feasibility: { status: "ok" } | { status: "insufficient"; needed: number; available: number; path: string } | { status: "unknown"; path: string } | null;
  vacuum: {
    requested_at: string | null;
    attempt_started_at: string | null;
    completed_at: string | null;
    last_result: { at: string; db_bytes_before: number; db_bytes_after: number; reclaimed_bytes: number; error: string | null } | null;
  } | null;
  checkpoint: { at: string; busy: boolean; wal_frames: number; checkpointed_frames: number } | null;
  checkpoint_interval_secs?: number;
  wal_checkpoint_bytes?: number;
  plugin_sql_mode?: string | null;
};
export const toDatabaseStatus = (w: WireDatabaseStatus): DatabaseStatus => ({
  backend: w.backend,
  disk: w.disk
    ? {
        dbBytes: w.disk.db_bytes,
        walBytes: w.disk.wal_bytes,
        dbFree: w.disk.db_fs_free,
        tempFree: w.disk.temp_fs_free,
        sameFilesystem: w.disk.same_filesystem,
        dbPath: w.disk.db_path,
        tempPath: w.disk.temp_path,
      }
    : null,
  feasibility: w.feasibility,
  vacuum: w.vacuum
    ? {
        requestedAt: instant(w.vacuum.requested_at),
        attemptStartedAt: instant(w.vacuum.attempt_started_at),
        completedAt: instant(w.vacuum.completed_at),
        lastResult: w.vacuum.last_result
          ? {
              at: w.vacuum.last_result.at,
              bytesBefore: w.vacuum.last_result.db_bytes_before,
              bytesAfter: w.vacuum.last_result.db_bytes_after,
              reclaimed: w.vacuum.last_result.reclaimed_bytes,
              error: w.vacuum.last_result.error,
            }
          : null,
      }
    : null,
  checkpoint: w.checkpoint
    ? { at: w.checkpoint.at, busy: w.checkpoint.busy, walFrames: w.checkpoint.wal_frames, checkpointedFrames: w.checkpoint.checkpointed_frames }
    : null,
  checkpointIntervalSecs: w.checkpoint_interval_secs ?? 0,
  walCheckpointBytes: w.wal_checkpoint_bytes ?? 0,
  pluginSqlMode: w.plugin_sql_mode ?? null,
});

type WireJetstream = {
  protocol: string | null;
  host: string | null;
  connected: boolean;
  compression: boolean;
  dictionary_id: number | null;
  applied_seq: number | null;
  applied_time_us: number | null;
  lag_ms: number | null;
  worker_queue_depths?: number[];
  now_ms: number;
  worker_busy_since_ms?: (number | null)[];
};

/** A purge filter as /admin/events/count and /admin/events/purge take it, unset fields left out. */
function wirePurge({ eventType, severity, category, subject, after, before }: EventPurgeFilter): Record<string, string> {
  const wire = { event_type: eventType, severity, category, subject, after, before };
  return Object.fromEntries(Object.entries(wire).filter((entry): entry is [string, string] => Boolean(entry[1])));
}

export function createHappyViewAdapter(options: HappyViewAdapterOptions): AdminApi {
  // Plan limits the instance has named in a refusal this session.
  const knownLimits = new Map<string, PlanLimit>((options.planLimits ?? []).map((l) => [l.limit, l]));
  const defaultTokenCost = options.defaultTokenCost ?? 1;
  /** Records seen in a list, by URI: the admin API has no single-record read. */
  const seen = new Map<string, IndexedRecord>();

  async function request<T>(method: string, target: string, json?: unknown, init?: { cache?: RequestCache; body?: RawBody }): Promise<T> {
    const [path, search] = target.split("?") as [string, string | undefined];
    let response: Response;
    try {
      response = await options.send({
        method,
        path,
        query: search ? new URLSearchParams(search) : undefined,
        json,
        ...(init?.body ? { body: init.body } : {}),
        ...(init?.cache ? { cache: init.cache } : {}),
      });
    } catch (cause) {
      if (cause instanceof AdminApiError) throw cause;
      throw new AdminApiError("network", "The instance didn't answer.");
    }
    if (response.status === 204) return undefined as T;
    let payload: unknown = null;
    try {
      payload = await response.json();
    } catch {
      payload = null;
    }
    if (!response.ok) {
      const wire = (payload ?? {}) as {
        error?: string;
        message?: string;
        issues?: ValidationIssue[];
        removed_globals?: unknown;
        limit?: unknown;
        max?: unknown;
        current?: unknown;
        actionUrl?: unknown;
        actionLabel?: unknown;
      };
      if (wire.error === "LimitReached") {
        const planLimit = toPlanLimit(wire);
        if (planLimit) knownLimits.set(planLimit.limit, planLimit);
        throw new AdminApiError("forbidden", wire.message ?? "A limit on this instance doesn't allow this.", { status: response.status, code: "LimitReached", planLimit });
      }
      // The identity-mode routes (spaces-fix's contract, Dec 3).
      if (response.status === 409 && wire.error === "confirm") {
        throw new AdminApiError("invalid", (wire as { warning?: string }).warning ?? "Type the current DID to confirm the change.", { status: 409, code: "confirm" });
      }
      if (response.status === 409 && wire.error === "identity changed") {
        throw new AdminApiError("invalid", "Someone else changed the identity since this page read it. Look at it again before changing it.", { status: 409, code: "identity changed" });
      }
      if (response.status === 401 && wire.error === "attached account session expired") {
        throw new AdminApiError("invalid", "The attached account's session has expired. Sign in as it again.", { status: 401, code: "attached account session expired" });
      }
      if (response.status === 409 && wire.error === "CopyRemains") {
        const remains = new AdminApiError("invalid", wire.message ?? "A space may still be at this address on the creator's PDS.", { status: 409, code: "CopyRemains" });
        const remove = (wire as { remove?: unknown }).remove;
        throw typeof remove === "string" ? Object.assign(remains, { detail: remove }) : remains;
      }
      if (response.status === 401 && wire.error === "ReauthRequired") {
        throw new AdminApiError("invalid", "Sign in again to confirm this.", { status: 401, code: "ReauthRequired" });
      }
      if (response.status === 429) {
        const wait = Number(response.headers.get("Retry-After"));
        throw new AdminApiError("unavailable", `The PLC directory is busy.${Number.isFinite(wait) && wait > 0 ? ` Try again in ${Math.ceil(wait)} seconds.` : " Try again in a minute."}`, { status: 429 });
      }
      if (wire.error === "SpaceConsentUnavailable") {
        // happyview#547: the instance can't offer the polyfill permission set (a PUBLIC_URL with a port, or no DID).
        throw new AdminApiError("invalid", wire.message ?? "This instance can't ask users for space consent yet: it needs a public URL without a port and a DID.", { status: response.status });
      }
      throw new AdminApiError(kindForStatus(response.status), wire.message ?? wire.error ?? `The instance answered ${response.status}.`, {
        status: response.status,
        issues: wire.issues,
        // With a message beside it, `error` is a code.
        code: wire.message ? wire.error : undefined,
        removedGlobals: Array.isArray(wire.removed_globals) ? wire.removed_globals.filter((g): g is string => typeof g === "string") : undefined,
      });
    }
    return payload as T;
  }

  /** Resolve with `fallback` if `promise` takes longer than the extras timeout. */
  function soon<T>(promise: Promise<T>, fallback: T): Promise<T> {
    return Promise.race([
      promise,
      new Promise<T>((resolve) => setTimeout(() => resolve(fallback), options.extrasTimeoutMs ?? 2500)),
    ]);
  }

  /** A read that may be refused for a narrower permission; the screen goes on without it. */
  async function optional<T>(promise: Promise<T>): Promise<T | undefined> {
    try {
      return await promise;
    } catch (cause) {
      if (cause instanceof AdminApiError && (cause.kind === "forbidden" || cause.kind === "not-found")) return undefined;
      throw cause;
    }
  }

  const enc = encodeURIComponent;

  /** Record counts by collection, or undefined when they can't be had in time. */
  async function counts(): Promise<Map<string, number> | undefined> {
    const stats = await optional(request<{ collections: { collection: string; count: number }[] }>("GET", "/admin/stats"));
    return stats ? new Map(stats.collections.map((c) => [c.collection, c.count])) : undefined;
  }

  /** One collection's count, which the instance may give up on (`count: null`). */
  async function recordCount(nsid: string): Promise<number | undefined> {
    const answer = await optional(request<{ count: number | null }>("GET", `/admin/lexicons/${enc(nsid)}/record-count`));
    return answer?.count ?? undefined;
  }

  /** The stored row, for the fields an upsert would otherwise reset; undefined for a lexicon not stored yet. */
  async function stored(nsid: string): Promise<WireLexicon | undefined> {
    try {
      return await request<WireLexicon>("GET", `/admin/lexicons/${enc(nsid)}`);
    } catch (cause) {
      if (cause instanceof AdminApiError && cause.kind === "not-found") return undefined;
      throw cause;
    }
  }

  /**
   * An upload that keeps what the stored row already says. POST is an upsert
   * that resets `token_cost` and `backfill` to what it's sent; `indexed` it
   * keeps when left out.
   */
  function upload(
    json: unknown,
    row: WireLexicon | undefined,
    changes: { indexed?: boolean; backfill?: boolean; tokenCost?: number | null; rateLimited?: boolean } = {},
  ) {
    const tokenCost = changes.tokenCost !== undefined ? changes.tokenCost : row?.token_cost;
    return request<{ id: string; revision: number; issues?: ValidationIssue[]; backfill_job_id?: string | null }>("POST", "/admin/lexicons", {
      lexicon_json: json,
      ...(row ? { backfill: row.backfill ?? false } : changes.backfill !== undefined ? { backfill: changes.backfill } : {}),
      ...(changes.indexed !== undefined ? { indexed: changes.indexed } : {}),
      // Left out, the instance keeps what it has stored.
      ...(changes.rateLimited !== undefined ? { rate_limited: changes.rateLimited } : {}),
      ...(tokenCost != null ? { token_cost: tokenCost } : {}),
    });
  }

  async function publishing(): Promise<Map<string, WirePublishingLexicon>> {
    const overview = await optional(request<{ lexicons: WirePublishingLexicon[] }>("GET", "/admin/lexicon-publishing"));
    return new Map((overview?.lexicons ?? []).map((l) => [l.nsid, l]));
  }

  type WireDnsCheck = WireDns & { record_name: string; expected_did: string | null };
  const toResolution = (check: WireDnsCheck, covers: number): Resolution => ({
    name: check.record_name,
    expected: check.expected_did ? `did=${check.expected_did}` : null,
    found: check.did ? `did=${check.did}` : null,
    error: check.error ?? undefined,
    covers,
  });
  const covering = (lexicons: Map<string, WirePublishingLexicon>, domain: string) => [...lexicons.keys()].filter((n) => nsidAuthority(n) === domain).length || 1;

  async function dns(): Promise<Map<string, string | null>> {
    const records = await optional(request<WireDns[]>("GET", "/admin/lexicon-publishing/dns"));
    return new Map((records ?? []).map((r) => [r.authority, r.did]));
  }

  /**
   * The last day's runs by trigger, or undefined when metrics can't be read.
   * Metrics list only scripts that ran, so a script missing from an answer
   * ran 0 times (see `statsFor`), which is not the same as not knowing.
   */
  async function metrics(): Promise<Map<string, ScriptStats> | undefined> {
    const response = await optional(request<{ scripts: WireMetricRow[]; enabled?: boolean }>("GET", "/admin/metrics/scripts?window=24h"));
    // Recording off: a missing row means "not recorded", not "0 runs".
    if (!response || response.enabled === false) return undefined;
    const byTrigger = new Map<string, ScriptStats>();
    for (const row of response.scripts) {
      // One trigger served by two layers in the window has two rows; add them up.
      const before = byTrigger.get(row.trigger);
      const failures = Object.entries(row.outcomes).reduce((n, [outcome, count]) => (outcome === "ok" ? n : n + count), 0);
      const mean = row.wall_ms.mean;
      byTrigger.set(row.trigger, {
        window: "24h",
        runs: (before?.runs ?? 0) + row.runs,
        meanMs:
          before?.meanMs != null && mean != null
            ? (before.meanMs * before.runs + mean * row.runs) / (before.runs + row.runs)
            : (mean ?? before?.meanMs ?? null),
        peakMemoryBytes: Math.max(before?.peakMemoryBytes ?? 0, row.memory_peak_bytes.max ?? 0) || null,
        failures: (before?.failures ?? 0) + failures,
      });
    }
    return byTrigger;
  }

  function statsFor(id: string, stats: Map<string, ScriptStats> | undefined): ScriptStats | undefined {
    if (!stats) return undefined;
    return stats.get(id) ?? { window: "24h", runs: 0, meanMs: null, peakMemoryBytes: null, failures: 0 };
  }

  function toScript(wire: WireScript, stats?: ScriptStats): ScriptSummary {
    const { trigger, nsid } = splitScriptId(wire.id);
    return {
      id: wire.id,
      trigger,
      nsid,
      language: wire.script_type,
      description: wire.description ?? undefined,
      source: wire.layer ?? "manual",
      path: wire.path ?? undefined,
      updatedAt: instant(wire.updated_at) ?? undefined,
      runnable: wire.runnable ?? true,
      locked: wire.locked,
      editedSinceDeploy: wire.edited_since_deploy ?? null,
      stats,
      needsMigration: wire.needs_migration ?? [],
      module: wire.module ?? null,
      recreatable: wire.recreatable ?? true,
      shadowsStored: wire.shadows_stored ?? false,
    };
  }

  function toPublication(wire: WirePublishingLexicon | undefined): Publication | undefined {
    if (!wire) return undefined;
    const error = wire.publication?.last_error;
    return {
      status: wire.status,
      publishedAt: wire.publication?.published_at ?? undefined,
      destination: wire.target?.did ? { did: wire.target.did, handle: wire.target.handle ?? undefined } : undefined,
      rulePattern: wire.rule_pattern ?? undefined,
      autoPublish: wire.auto_publish,
      publishedTo: wire.publication?.did && wire.publication.did !== wire.target?.did ? wire.publication.did : undefined,
      unavailableReason: wire.target?.unavailable_reason ?? undefined,
      canUnpublish: wire.target?.can_unpublish ?? true,
      lastError: error ? { message: error, at: instant(wire.publication?.last_attempt_at ?? null) ?? undefined } : undefined,
    };
  }

  function summarize(
    wire: WireLexicon,
    ctx: { counts?: Map<string, number>; scripts: WireScript[]; publishing: Map<string, WirePublishingLexicon>; dns: Map<string, string | null> },
  ): LexiconSummary {
    const type = asType(wire.lexicon_type);
    const slots = handlerSlots(type);
    const ids = new Set(ctx.scripts.map((s) => s.id));
    const domain = nsidAuthority(wire.id);
    const json = wire.lexicon_json as { defs?: { main?: { description?: string } } } | undefined;
    return {
      nsid: wire.id,
      type,
      source: wire.layer ?? wire.source ?? "manual",
      description: json?.defs?.main?.description,
      authority: { domain, did: ctx.dns.get(domain) ?? null },
      recordCount: type === "record" && ctx.counts ? (ctx.counts.get(wire.id) ?? 0) : undefined,
      handlers: { set: slots.filter((slot) => ids.has(scriptId(slot.trigger, wire.id))).length, total: slots.length },
      publication: toPublication(ctx.publishing.get(wire.id)),
      createdAt: instant(wire.created_at) ?? undefined,
      updatedAt: instant(wire.updated_at) ?? undefined,
      path: wire.path ?? undefined,
      revision: wire.revision,
      locked: wire.locked,
      editedSinceDeploy: wire.edited_since_deploy ?? null,
      declared: wire.declared ?? false,
      plugin: wire.plugin_id ? { id: wire.plugin_id, droppedAt: instant(wire.plugin_dropped_at ?? null) ?? undefined } : undefined,
      backfill: type === "record" ? wire.backfill : undefined,
      lastFetchedAt: instant(wire.last_fetched_at ?? null) ?? undefined,
      authorityDid: wire.authority_did ?? undefined,
      shadowsStored: wire.shadows_stored,
    };
  }

  // Whether the instance counts records in the lexicon list itself (happyview#610):
  // unknown until the first answer, then the old per-collection counts only when it doesn't.
  let listCounts: boolean | undefined;
  // `counts=true` needs records:read; a viewer without it gets the list uncounted.
  let countsRefused = false;
  const lexiconRows = async (query: LexiconQuery): Promise<{ rows: WireLexicon[]; cursor: string | null }> => {
    const ask = async (counted: boolean) => {
      const answer = await request<WireLexicon[] | { lexicons: WireLexicon[]; cursor?: string | null }>("GET", `/admin/lexicons${lexiconQueryString(query, counted)}`);
      return Array.isArray(answer) ? { rows: answer, cursor: null } : { rows: answer.lexicons, cursor: answer.cursor ?? null };
    };
    if (countsRefused || query.sort === "record_count") return ask(!countsRefused);
    try {
      return await ask(true);
    } catch (cause) {
      if (!(cause instanceof AdminApiError && cause.kind === "forbidden")) throw cause;
      countsRefused = true;
      return ask(false);
    }
  };
  const lexiconPage = async (query: LexiconQuery): Promise<{ lexicons: LexiconSummary[]; cursor: string | null }> => {
    // DNS lookups (five seconds each) and collection counts are slow; the
    // list goes on without whichever isn't back in time.
    const oldCounts = () => (listCounts === false ? soon(counts().catch(() => undefined), undefined) : Promise.resolve(undefined));
    const [page, scripts, early, publishingMap, dnsMap] = await Promise.all([
      lexiconRows(query),
      optional(request<WireScript[]>("GET", "/admin/scripts")),
      oldCounts(),
      publishing(),
      soon(dns().catch(() => new Map<string, string | null>()), new Map<string, string | null>()),
    ]);
    const records = page.rows.filter((l) => asType(l.lexicon_type) === "record");
    const counted = records.some((l) => typeof l.record_count === "number");
    if (records.length) listCounts = counted;
    let countMap: Map<string, number> | undefined;
    if (counted) countMap = new Map(records.flatMap((l) => (typeof l.record_count === "number" ? [[l.id, l.record_count] as const] : [])));
    // An instance that doesn't count them here (or a viewer it won't count for): the per-collection counts.
    else if (records.length) countMap = early ?? (await soon(counts().catch(() => undefined), undefined));
    const ctx = { counts: countMap, scripts: scripts ?? [], publishing: publishingMap, dns: dnsMap };
    return { lexicons: page.rows.map((l) => summarize(l, ctx)), cursor: page.cursor };
  };

  // The public /config, read once per adapter: the rate-limit defaults and features come from it.
  type PublicConfig = {
    default_rate_limit_capacity?: unknown;
    default_rate_limit_refill_rate?: unknown;
    features?: unknown;
    version?: unknown;
    public_url?: unknown;
    database_backend?: unknown;
    jetstream_url?: unknown;
    relay_url?: unknown;
    plc_url?: unknown;
    platform_managed?: unknown;
    configErrors?: unknown;
  };
  const configCache = options.configCache ?? { read: null };
  const publicConfig = (): Promise<PublicConfig> => {
    configCache.read ??= request<PublicConfig>("GET", "/config").catch((cause) => {
      configCache.read = null;
      throw cause;
    });
    return configCache.read as Promise<PublicConfig>;
  };

  /**
   * One page of a list route (happyview#612): a bare array, or `{<key>: [...]}`,
   * before paging; `{<key>: [...], cursor}` when a page was asked for.
   */
  const pageRows = async <W, T>(path: string, key: string, query: ListPageQuery, map: (row: W) => T): Promise<ListPage<T>> => {
    const answer = await request<W[] | Record<string, unknown>>("GET", `${path}${listQueryString(query)}`);
    const rows = Array.isArray(answer) ? answer : ((answer[key] as W[] | undefined) ?? []);
    const cursor = Array.isArray(answer) ? null : typeof answer.cursor === "string" ? answer.cursor : null;
    return { items: rows.map(map), cursor };
  };
  const toApiClient = (c: WireApiClient): ApiClient => ({
        id: c.id,
        key: c.client_key,
        name: c.name,
        clientUri: c.client_uri,
        clientIdUrl: c.client_id_url,
        scopes: c.scopes,
        rateLimitCapacity: c.rate_limit_capacity ?? null,
        rateLimitRefill: c.rate_limit_refill_rate ?? null,
        rateLimitEnabled: !options.rateLimitOff
          ? undefined
          : c.rate_limit_mode
            ? c.rate_limit_mode !== "off"
            : typeof c.rate_limit_enabled === "boolean"
              ? c.rate_limit_enabled
              : undefined,
        redirectUris: Array.isArray(c.redirect_uris) ? c.redirect_uris : undefined,
        type: c.client_type === "public" || c.client_type === "confidential" ? c.client_type : undefined,
        active: c.is_active,
        createdAt: instant(c.created_at),
        builtin: c.id.startsWith("builtin-") || c.client_key === "hvc_hpy",
        // Only trusted where the release has it; a missing field isn't "own app".
        spaceConsent: options.spaceConsent && typeof c.require_space_consent === "boolean" ? c.require_space_consent : undefined,
        allowedOrigins: c.allowed_origins === undefined ? undefined : (c.allowed_origins ?? []),
        ownerDid: c.owner_did,
        parentClientId: c.parent_client_id,
      });
  const toSecret = (w: WireSecret): ClientSecret => ({
    id: w.id,
    label: w.label,
    createdAt: instant(w.created_at),
    lastUsedAt: instant(w.last_used_at),
    revokedAt: instant(w.revoked_at),
  });
  const toSigningKey = (k: WireSigningKey): OAuthKey => ({
    kid: k.kid,
    status: k.status,
    createdAt: instant(k.created_at),
    activatesAt: instant(k.activates_at),
    sessionCount: k.session_count,
  });
  const toRotation = (r: WireRotation): KeyRotation => ({ kid: r.kid, status: r.status, activatesAt: instant(r.activates_at), orphanedSessions: r.orphaned_sessions });
  const clientPath = (id: string) => `/admin/api-clients/${enc(id)}`;
  type WireApiKey = { id: string; name: string; key_prefix: string; permissions: string[]; created_at: string; last_used_at: string | null; revoked_at: string | null };
  const toApiKey = (k: WireApiKey): AdminApiKey => ({
        id: k.id,
        name: k.name,
        prefix: k.key_prefix,
        permissions: k.permissions,
        createdAt: instant(k.created_at),
        lastUsedAt: instant(k.last_used_at),
        revokedAt: instant(k.revoked_at),
      });

  /** The identity-mode steps, as spaces-fix's routes take them (GET/PUT /admin/service-identity/…, Dec 3). */
  const identitySetup = (): IdentitySetup => {
    const base = "/admin/service-identity/setup";
    return {
      async status() {
        const w = await request<{
          identity_mode: IdentityMode | null;
          did: string | null;
          identity_configured: boolean;
          plc_verified: boolean;
          setup_complete: boolean;
          allowed_modes?: Partial<Record<IdentityMode, { ok: boolean; reason?: string }>>;
          attach?: { attached_account_did: string | null; signed_in: boolean; code_requested: boolean };
          did_web?: { hosts?: { host: string; primary: boolean }[]; chosen?: string | null };
        }>("GET", base);
        return {
          mode: w.identity_mode,
          configured: w.identity_configured,
          plcVerified: w.plc_verified,
          complete: w.setup_complete,
          allowed: w.allowed_modes,
          attach: w.attach ? { signedIn: w.attach.signed_in, codeRequested: w.attach.code_requested } : undefined,
          // hv#623, detected by its presence (MARVIN, Dec 3): an instance without it has no `did_web`.
          didWeb: w.did_web && typeof w.did_web === "object" && Array.isArray(w.did_web.hosts) ? { hosts: w.did_web.hosts, chosen: typeof w.did_web.chosen === "string" ? w.did_web.chosen : null } : undefined,
        };
      },
      async checkDidWebHost(host) {
        const w = await request<{ ok: boolean; reason?: string }>("POST", `${base}/did-web/check`, { host });
        return w.ok ? { ok: true } : { ok: false, reason: w.reason ?? `${host} doesn't reach this instance.` };
      },
      async changeMode(mode, attachedAccountDid, guard) {
        await request("PUT", "/admin/service-identity/mode", {
          mode,
          ...(attachedAccountDid ? { attached_account_did: attachedAccountDid } : {}),
          ...(guard?.expectedMode ? { expected_mode: guard.expectedMode } : {}),
          ...(guard?.confirmDid ? { confirm_did: guard.confirmDid } : {}),
          // hv#623: always named for a did:web; without it the did:web follows the request's domain.
          ...(guard?.didWebHost ? { did_web_host: guard.didWebHost } : {}),
        });
      },
      async registerPlc() {
        const w = await request<{ did: string }>("POST", `${base}/plc/register`);
        return { did: w.did };
      },
      async rotationKey() {
        // Read as bytes, outside every path that logs or echoes a body.
        const response = await options.send({ method: "GET", path: `${base}/rotation-key` });
        if (!response.ok) throw new AdminApiError(kindForStatus(response.status), response.status === 403 ? "setup is already complete" : `The instance answered ${response.status}.`, { status: response.status });
        return await response.blob();
      },
      didDocument: () => request<unknown>("GET", `${base}/did-document`),
      // Public, served for whichever host is asked: asked at the address this dashboard reaches the instance on.
      publishedDidDocument: () => request<unknown>("GET", "/.well-known/did.json"),
      attachSignIn: (identifier, returnTo) => request<{ url: string; state: string }>("POST", `${base}/attach/start`, { identifier, return_to: returnTo }),
      async attachConfirm(state) {
        await request("POST", `${base}/attach/confirm`, { state });
      },
      async requestPlcToken() {
        await request("POST", `${base}/plc/request`);
      },
      async submitPlcToken(token) {
        await request("POST", `${base}/plc/submit`, { token });
      },
      async checkPlc() {
        try {
          await request("POST", `${base}/plc/check`);
          return true;
        } catch (cause) {
          if (cause instanceof AdminApiError && cause.status === 409) return false;
          throw cause;
        }
      },
      async complete() {
        await request("POST", `${base}/complete`);
      },
    };
  };

  // Whether the instance has put a backfill among the jobs (happyview#613); and
  // whether it refused to (no backfill:read).
  let mergesBackfills = false;
  let backfillsRefused = false;
  // Backfills seen, so their controls go to HappyView's backfill routes.
  const backfillIds = new Set<string>();
  const backfillCollection = async (nsid: string): Promise<BackfillCollection> => {
    let r: { executor?: string | null; summary?: { message?: string; records?: number | null; state?: string | null; retry_at?: string | null } | null };
    try {
      r = await request("GET", `/admin/backfill/collections/${enc(nsid)}`);
    } catch (cause) {
      if (cause instanceof AdminApiError && (cause.status === 404 || cause.status === 405)) return { executor: null, summary: null };
      throw cause;
    }
    const state = r.summary?.state;
    return {
      executor: typeof r.executor === "string" && r.executor ? r.executor : null,
      summary:
        r.summary && typeof r.summary.message === "string"
          ? {
              message: r.summary.message,
              records: num(r.summary.records),
              state: state === "queued" || state === "running" || state === "complete" || state === "failed" ? state : null,
              retryAt: typeof r.summary.retry_at === "string" ? instant(r.summary.retry_at) : null,
            }
          : null,
    };
  };

  const listBackfills = async (): Promise<Job[]> => {
    try {
      const rows = await request<WireBackfill[]>("GET", "/admin/backfill/status");
      for (const row of rows) backfillIds.add(row.id);
      return rows.map(backfillToJob);
    } catch (cause) {
      // An instance without the backfill routes, or a key without backfill:read: jobs alone.
      if (cause instanceof AdminApiError && (cause.kind === "not-found" || cause.kind === "forbidden")) return [];
      throw cause;
    }
  };
  // A job's controls: a backfill's go to its own routes. An id not seen yet is
  // looked up, but a backfill list that won't load leaves an ordinary job's
  // controls working.
  const jobRoute = async (id: string) => {
    if (!backfillIds.has(id)) await listBackfills().catch(() => []);
    return backfillIds.has(id) ? `/admin/backfill/${enc(id)}` : `/admin/jobs/${enc(id)}`;
  };

  const spaceIdentityActions = (reauthSignIn: (action: string, returnTo: string) => Promise<string>): SpaceIdentityActions => {
    const base = (id: string) => `/admin/spaces/${enc(id)}/identity`;
    return {
      addRotationKey: (id, { key, position, confirmDid }) => request("POST", `${base(id)}/rotation-keys`, { key, position, confirmDid }),
      previewOperation: (id, changes) => request("POST", `${base(id)}/operations`, { changes, dryRun: true }),
      submitOperation: (id, changes, confirm) =>
        request("POST", `${base(id)}/operations`, {
          changes,
          confirmDid: confirm.confirmDid,
          confirmRelinquish: confirm.relinquish,
          acknowledgeWarnings: confirm.acknowledgeWarnings,
        }),
      exportRotationKey: (id, confirmDid) => request("POST", `${base(id)}/export-rotation-key`, { confirmDid }, { cache: "no-store" }),
      startHandoff: (id, input) => request("POST", `/admin/spaces/${enc(id)}/handoff`, input),
      cancelHandoff: (id, handoff, confirmDid) => request("POST", `/admin/spaces/${enc(id)}/handoff/${enc(handoff)}/cancel`, { confirmDid }),
      undelegate: (id, confirmDid) => request("POST", `/admin/spaces/${enc(id)}/undelegate`, { confirmDid }),
      cancelMove: (id, confirmDid) => request("POST", `/admin/spaces/${enc(id)}/move/cancel`, { confirmDid }),
      finishMove: (id, confirmDid) => request("POST", `/admin/spaces/${enc(id)}/move/finish`, { confirmDid }),
      abandonMove: (id, confirmDid) => request("POST", `/admin/spaces/${enc(id)}/move/abandon`, { confirmDid }),
      releaseMove: (id, confirmDid, checked) =>
        request("POST", `/admin/spaces/${enc(id)}/move/release`, { confirmDid, ...(checked ? { confirmCopyRemoved: checked } : {}) }),
      setHandoffSetting: (key, value) => request("PUT", `/admin/spaces/identity-settings/${enc(key)}`, { value }),
      reauthSignIn,
    };
  };

  return {
    capabilities: {
      recordSearch: false,
      ruleEdits: options.ruleEdits ?? false,
      rateLimitToggle: options.rateLimitToggle ?? false,
      // The same release gate: PUT and PATCH arrive with HappyView's CORS fix.
      patchRequests: options.ruleEdits ?? false,
      domainWrites: !options.platformManaged,
      ownerTransfer: !options.platformManaged,
      spaceConsent: options.spaceConsent ?? false,
      rateLimitOff: options.rateLimitOff ?? false,
      // The setup steps aren't open to a management ticket yet: HappyView's own /setup does it.
      identityModes: options.identityModes ?? false,
      spaceIdentity: Boolean(options.reauthSignIn),
    },

    async listLexicons() {
      const { lexicons } = await lexiconPage({});
      return lexicons;
    },

    listLexiconPage: (query) => lexiconPage(query),

    async getLexicon(nsid): Promise<LexiconDetail> {
      const wire = await request<WireLexicon>("GET", `/admin/lexicons/${enc(nsid)}`);
      const isRecord = asType(wire.lexicon_type) === "record";
      const [scripts, count, publishingMap, dnsOne, stats] = await Promise.all([
        optional(request<WireScript[]>("GET", `/admin/scripts?suffix=${enc(nsid)}`)),
        isRecord ? soon(recordCount(nsid).catch(() => undefined), undefined) : Promise.resolve(undefined),
        publishing(),
        soon(
          optional(request<WireDnsCheck>("GET", `/admin/lexicon-publishing/dns/${enc(nsid)}`)).catch(
            () => undefined,
          ),
          undefined,
        ),
        metrics().catch(() => undefined),
      ]);
      const countMap = count === undefined ? undefined : new Map([[nsid, count]]);
      const domain = nsidAuthority(nsid);
      const dnsMap = new Map<string, string | null>(dnsOne ? [[domain, dnsOne.did]] : []);
      const summary = summarize(wire, { counts: countMap, scripts: scripts ?? [], publishing: publishingMap, dns: dnsMap });
      const publication = publishingMap.get(nsid);
      return {
        ...summary,
        json: wire.lexicon_json ?? null,
        handlerSlots: handlerSlots(summary.type).map((slot) => {
          const id = scriptId(slot.trigger, nsid);
          const script = (scripts ?? []).find((s) => s.id === id);
          return { trigger: slot.trigger, scriptId: id, script: script && toScript(script, statsFor(id, stats)) };
        }),
        settings: {
          indexed: summary.type === "record" ? (wire.indexed ?? true) : undefined,
          tokenCost: summary.type === "query" || summary.type === "procedure" ? (wire.token_cost ?? null) : undefined,
          rateLimited: summary.type === "query" || summary.type === "procedure" ? (wire.rate_limited ?? true) : undefined,
          defaultTokenCost,
          autoPublish: publication?.rule_id ? publication.auto_publish : null,
        },
        resolution: dnsOne ? toResolution(dnsOne, covering(publishingMap, domain)) : undefined,
      };
    },

    async saveLexicon(json, options = {}) {
      const id = (json as { id?: unknown } | null)?.id;
      const row = typeof id === "string" ? await stored(id) : undefined;
      if (row && options.create) {
        throw new AdminApiError("invalid", `${id} already exists. Open it from the list to edit it.`, {
          issues: [{ path: "id", message: "A lexicon with this NSID already exists.", severity: "error" }],
        });
      }
      const result = await upload(json, row, row ? {} : { indexed: options.indexed, backfill: options.backfill });
      return { nsid: result.id, revision: result.revision, issues: result.issues ?? [], backfillJobId: result.backfill_job_id ?? null };
    },

    async checkLexiconDns(nsid) {
      const [check, lexicons] = await Promise.all([request<WireDnsCheck>("GET", `/admin/lexicon-publishing/dns/${enc(nsid)}`), publishing()]);
      return toResolution(check, covering(lexicons, nsidAuthority(nsid)));
    },

    async publishLexicon(nsid) {
      const response = await request<{ results: { nsid: string; ok: boolean; error: string | null }[] }>(
        "POST",
        "/admin/lexicon-publishing/publish",
        { nsids: [nsid] },
      );
      const result = response.results.find((r) => r.nsid === nsid);
      return result?.ok
        ? { ok: true as const, publishedAt: new Date().toISOString() }
        : { ok: false as const, error: result?.error ?? "The instance didn't publish it." };
    },

    async deleteLexicon(nsid, source, options = {}) {
      // A network lexicon is followed, not stored: stopping is its own route.
      if (source === "network") {
        const answer = await request<{ job_id?: string } | undefined>(
          "DELETE",
          `/admin/network-lexicons/${enc(nsid)}${options.deleteRecords ? "?delete_records=true" : ""}`,
        );
        return { jobId: answer?.job_id };
      }
      // Deleting its records too is a job (202 {job_id}); without them, a 204.
      const answer = await request<{ job_id?: string } | undefined>(
        "DELETE",
        `/admin/lexicons/${enc(nsid)}${options.deleteRecords ? "?delete_records=true" : ""}`,
      );
      return { jobId: answer?.job_id };
    },

    async resolveNetworkLexicon(nsid, signal) {
      // The host's send takes no signal (a management ticket per request), so
      // a stale lookup is dropped here: whatever it answers is never used.
      const aborted = new Promise<never>((_, reject) => {
        const stop = () => reject(new DOMException("The lookup was replaced.", "AbortError"));
        if (signal?.aborted) stop();
        else signal?.addEventListener("abort", stop, { once: true });
      });
      const [wire, row] = await Promise.race([
        Promise.all([
          request<{ nsid: string; authority_did: string; type: string | null; lexicon_json: unknown }>(
            "GET",
            `/admin/network-lexicons/resolve/${enc(nsid)}`,
          ),
          stored(nsid),
        ]),
        aborted,
      ]);
      return {
        nsid: wire.nsid,
        authorityDid: wire.authority_did,
        type: wire.type ? asType(wire.type) : undefined,
        json: wire.lexicon_json,
        exists: row !== undefined,
      };
    },

    async addNetworkLexicon(nsid, { indexed, backfill }) {
      // The network route defaults to no backfill, where an upload backfills
      // when left out; so an indexed one asks, to match (decision, Nov 2).
      const added = await request<{ nsid: string; authority_did: string; revision: number; backfill_job_id: string | null }>(
        "POST",
        "/admin/network-lexicons",
        { nsid, ...(indexed !== undefined ? { indexed } : {}), backfill: indexed === true && backfill !== false },
      );
      return { nsid: added.nsid, authorityDid: added.authority_did, revision: added.revision, backfillJobId: added.backfill_job_id ?? null };
    },

    async refetchNetworkLexicon(nsid) {
      // Following it again fetches the schema; the stored flag keeps indexing as it is.
      const wire = await request<WireLexicon>("GET", `/admin/lexicons/${enc(nsid)}`);
      await request("POST", "/admin/network-lexicons", { nsid, indexed: wire.indexed ?? true, backfill: false });
    },

    async updateLexiconSettings(nsid, patch: LexiconSettingsPatch) {
      if (patch.indexed !== undefined || patch.tokenCost !== undefined || patch.rateLimited !== undefined) {
        const wire = await request<WireLexicon>("GET", `/admin/lexicons/${enc(nsid)}`);
        // A project lexicon is changeable where HAP-548's server says it isn't locked.
        if (wire.layer === "project" && wire.locked !== false) {
          throw new AdminApiError("invalid", `Defined in ${wire.path ?? "the project file"}. Change it there.`, { status: 409 });
        }
        if (wire.layer === "network" || wire.source === "network") {
          if (patch.tokenCost !== undefined || patch.rateLimited !== undefined) {
            throw new AdminApiError("invalid", "A network lexicon's token cost and rate limiting aren't changed here.");
          }
          // Re-follow it with the new flag. Never POST /admin/lexicons for a
          // network id: that quietly turns it into an uploaded lexicon. No
          // backfill: turning indexing on starts from new records.
          await request("POST", "/admin/network-lexicons", { nsid, indexed: patch.indexed, backfill: false });
        } else {
          // Indexing and token cost ride on the upload: re-send the stored document with them.
          await upload(wire.lexicon_json, wire, { indexed: patch.indexed, tokenCost: patch.tokenCost, rateLimited: patch.rateLimited });
        }
      }
      if (patch.autoPublish !== undefined && patch.autoPublish !== null) {
        const rule = (await publishing()).get(nsid)?.rule_id;
        if (!rule) throw new AdminApiError("invalid", "No publishing rule matches this lexicon.");
        await request("PATCH", `/admin/lexicon-publishing/rules/${enc(rule)}`, { auto_publish: patch.autoPublish });
      }
    },

    async listLexiconServices(nsid) {
      const entries = await request<{ id: number; fragment_id: string; service_type: string; access_mode: string }[]>(
        "GET",
        `/admin/lexicons/${enc(nsid)}/services`,
      );
      return entries.map(
        (e): ServiceEntry => ({ id: String(e.id), fragment: e.fragment_id, type: e.service_type, access: asAccess(e.access_mode) }),
      );
    },

    async removeLexiconFromService(nsid, serviceId) {
      await request("DELETE", `/admin/service-entries/${enc(serviceId)}/xrpcs`, { lexicon_ids: [nsid] });
    },

    async listRecords(nsid, query = {}) {
      const params = new URLSearchParams({ collection: nsid, limit: String(query.limit ?? 25) });
      if (query.cursor) params.set("cursor", query.cursor);
      // HAP-623 (happyview#611). An older release ignores them; see below.
      if (query.did) params.set("did", query.did);
      if (query.after) params.set("after", query.after);
      if (query.before) params.set("before", query.before);
      if (query.field && query.value !== undefined) {
        params.set("field", query.field);
        params.set("value", query.value);
      }
      if (query.dir) {
        params.set("sort", "indexed_at");
        params.set("dir", query.dir);
      }
      const page = await request<{
        records: { uri: string; did: string; collection: string; rkey: string; cid: string; indexed_at: string; record: unknown; labels?: unknown[] }[];
        cursor?: string;
      }>("GET", `/admin/records?${params}`);
      const records = page.records.map((r): IndexedRecord => {
        const value = r.record as { createdAt?: unknown } | null;
        return {
          uri: r.uri,
          did: r.did,
          collection: r.collection,
          rkey: r.rkey,
          cid: r.cid,
          createdAt: typeof value?.createdAt === "string" ? value.createdAt : undefined,
          indexedAt: instant(r.indexed_at),
          value: r.record,
          labels: (r.labels ?? []).map((label) =>
            typeof label === "string" ? { value: label, source: null } : { value: String((label as { val?: string }).val ?? ""), source: (label as { src?: string }).src ?? null },
          ),
        };
      });
      for (const record of records) seen.set(record.uri, record);
      // A release before the filters answers as if none were asked: what it
      // sent is filtered here, and the page says the instance didn't.
      if (filtersRecords(query) && records.some((r) => !recordMatches(r, query))) {
        return { records: records.filter((r) => recordMatches(r, query)), cursor: page.cursor, unfiltered: true };
      }
      return { records, cursor: page.cursor };
    },

    async getRecord(uri) {
      const record = seen.get(uri);
      if (!record) throw new AdminApiError("not-found", "Open this record from its lexicon's Records tab.");
      return record;
    },

    async deleteRecord(uri) {
      await request("DELETE", `/admin/records?uri=${enc(uri)}`);
      seen.delete(uri);
    },

    async recordDeletion(nsid) {
      const answer = await request<{ count: number | null; deletable?: boolean; not_deletable_reason?: string | null }>("GET", `/admin/lexicons/${enc(nsid)}/record-count`);
      return { count: answer.count, deletable: answer.deletable ?? true, reason: answer.not_deletable_reason ?? null };
    },

    async deleteCollectionRecords(nsid) {
      const answer = await request<{ job_id: string }>("DELETE", `/admin/records/collection?collection=${enc(nsid)}`);
      return { jobId: answer.job_id };
    },

    async reconcileCollection(nsid, { apply }) {
      const answer = await request<{ job_id: string }>("POST", "/admin/records/collection/reconcile", { collection: nsid, dry_run: !apply });
      return { jobId: answer.job_id };
    },

    async listScripts() {
      const [scripts, stats] = await Promise.all([request<WireScript[]>("GET", "/admin/scripts"), metrics()]);
      return scripts.map((s) => toScript(s, statsFor(s.id, stats)));
    },

    async listJobs(query = {}) {
      const params = new URLSearchParams({ limit: String(query.limit ?? 25) });
      if (query.status) params.set("status", query.status);
      if (query.cursor) params.set("cursor", query.cursor);
      // HAP-623 (happyview#613). An older release ignores them; see below.
      if (query.type) params.set("type", query.type);
      if (query.q?.trim()) params.set("q", query.q.trim());
      if (query.dir) {
        params.set("sort", "created_at");
        params.set("dir", query.dir);
      }
      const merge = query.includeBackfills && !backfillsRefused;
      const ask = (withBackfills: boolean) => {
        const sent = new URLSearchParams(params);
        if (withBackfills) sent.set("include", "backfills");
        return request<{ jobs: (WireJob & { backfill?: WireBackfill })[]; cursor?: string | null }>("GET", `/admin/jobs?${sent}`);
      };
      let page;
      try {
        page = await ask(Boolean(merge));
      } catch (cause) {
        // A key without backfill:read: the jobs alone.
        if (!(merge && cause instanceof AdminApiError && cause.kind === "forbidden")) throw cause;
        backfillsRefused = true;
        page = await ask(false);
      }
      const jobs = page.jobs.map((row) => {
        if (row.job_type === "happyview.backfill" && row.backfill) {
          backfillIds.add(row.backfill.id);
          mergesBackfills = true;
          return backfillToJob(row.backfill);
        }
        return toJob(row);
      });
      // A release before the filters answers as if none were asked: what it sent is filtered here.
      const kept = query.type || query.q?.trim() ? jobs.filter((j) => jobMatches(j, query)) : jobs;
      return { jobs: kept, cursor: page.cursor ?? undefined, backfillsMerged: Boolean(merge) && mergesBackfills };
    },

    listBackfills,

    async backfillFailures(id) {
      // One row is enough: the counts are exact for the whole job.
      const answer = await request<{ counts?: { kind: string; count: number; retryable: boolean }[]; capped?: boolean; cap?: number }>(
        "GET",
        `/admin/backfill/${enc(id)}/errors?limit=1`,
      );
      return { counts: (answer.counts ?? []).filter((c) => c.count > 0), capped: answer.capped === true, cap: answer.cap };
    },

    async backfillErrors(id, query) {
      const params = new URLSearchParams({ kind: query.kind, limit: String(query.limit ?? 25) });
      if (query.cursor) params.set("cursor", query.cursor);
      const page = await request<{ errors?: { did: string; collection: string | null; message: string; attempts: number; last_at: string }[]; cursor?: string | null }>(
        "GET",
        `/admin/backfill/${enc(id)}/errors?${params}`,
      );
      return {
        errors: (page.errors ?? []).map((e) => ({ did: e.did, collection: e.collection, message: e.message, attempts: e.attempts, lastAt: instant(e.last_at) })),
        cursor: page.cursor ?? null,
      };
    },

    async backfillRepos(id, query) {
      const params = new URLSearchParams({ phase: query.phase, limit: String(query.limit ?? 25) });
      if (query.cursor) params.set("cursor", query.cursor);
      const page = await request<{ repos?: { did: string; pds_endpoint: string | null; records_fetched: number }[]; cursor?: string | null }>(
        "GET",
        `/admin/backfill/${enc(id)}/repos?${params}`,
      );
      return { repos: (page.repos ?? []).map((r) => ({ did: r.did, pdsEndpoint: r.pds_endpoint, recordsFetched: r.records_fetched })), cursor: page.cursor ?? null };
    },

    async backfillPdsSummary(id) {
      const answer = await request<{ pds_endpoints?: { pds_endpoint: string; total_repos: number; completed_repos: number; total_records: number; rate_limited?: number }[] }>(
        "GET",
        `/admin/backfill/${enc(id)}/pds-summary`,
      );
      return (answer.pds_endpoints ?? []).map((p) => ({
        pdsEndpoint: p.pds_endpoint,
        totalRepos: p.total_repos,
        completedRepos: p.completed_repos,
        totalRecords: p.total_records,
        rateLimited: p.rate_limited ?? 0,
      }));
    },

    async clearBackfillDetails(id) {
      await request("DELETE", `/admin/backfill/${enc(id)}/details`);
    },

    async clearAllBackfillDetails() {
      await request("DELETE", "/admin/backfill/details");
    },

    async listJobSchedules() {
      try {
        const answer = await request<{ schedules?: WireSchedule[] }>("GET", "/admin/job-schedules");
        return (answer.schedules ?? []).map(toSchedule);
      } catch (cause) {
        if (cause instanceof AdminApiError && cause.kind === "not-found") return [];
        throw cause;
      }
    },

    async getJobSchedule(id) {
      return toSchedule(await request<WireSchedule>("GET", `/admin/job-schedules/${enc(id)}`));
    },

    async pauseJobSchedule(id) {
      return toSchedule(await request<WireSchedule>("POST", `/admin/job-schedules/${enc(id)}/pause`));
    },

    async resumeJobSchedule(id) {
      return toSchedule(await request<WireSchedule>("POST", `/admin/job-schedules/${enc(id)}/resume`));
    },

    async deleteJobSchedule(id) {
      await request("DELETE", `/admin/job-schedules/${enc(id)}`);
    },

    async retryBackfillFailures(id, kinds) {
      return request<{ id: string }>("POST", `/admin/backfill/${enc(id)}/retry-failed`, kinds ? { kinds } : {});
    },

    async getJob(id) {
      // A backfill already seen is read from the backfill list, never as a job.
      if (backfillIds.has(id)) {
        const known = (await listBackfills()).find((b) => b.id === id);
        if (known) return known;
      }
      try {
        return toJob(await request<WireJob>("GET", `/admin/jobs/${enc(id)}`));
      } catch (cause) {
        if (!(cause instanceof AdminApiError && cause.kind === "not-found")) throw cause;
        const backfill = (await listBackfills()).find((b) => b.id === id);
        if (!backfill) throw cause;
        return backfill;
      }
    },

    async getJobLogs(id, query = {}) {
      const params = new URLSearchParams({ limit: String(query.limit ?? 500) });
      if (query.after) params.set("cursor", query.after);
      const page = await request<{ logs?: { id: string; level: string; message: string; createdAt: string }[]; cursor?: string | null }>(
        "GET",
        `/admin/jobs/${enc(id)}/logs?${params}`,
      );
      return {
        logs: (page?.logs ?? []).map((l) => ({ id: l.id, level: l.level, message: l.message, at: instant(l.createdAt) ?? l.createdAt })),
        cursor: page?.cursor ?? null,
      };
    },

    async cancelJob(id) {
      await request("POST", `${await jobRoute(id)}/cancel`);
    },

    async pauseJob(id) {
      await request("POST", `${await jobRoute(id)}/pause`);
    },

    async resumeJob(id) {
      await request("POST", `${await jobRoute(id)}/resume`);
    },

    async countEvents(filter) {
      const params = new URLSearchParams(Object.entries(wirePurge(filter)));
      return (await request<{ count: number }>("GET", `/admin/events/count${params.size ? `?${params}` : ""}`)).count;
    },

    async purgeEvents(filter) {
      const answer = await request<{ job_id: string }>("POST", "/admin/events/purge", wirePurge(filter));
      return { jobId: answer.job_id };
    },

    async listEvents(query = {}) {
      const params = new URLSearchParams({ limit: String(query.limit ?? 50) });
      if (query.severity) params.set("severity", query.severity);
      if (query.category) params.set("category", query.category);
      if (query.subject) params.set("subject", query.subject);
      if (query.after) params.set("after", query.after);
      if (query.before) params.set("before", query.before);
      if (query.cursor) params.set("cursor", query.cursor);
      const page = await request<{ events: WireEvent[]; cursor?: string | null }>("GET", `/admin/events?${params}`);
      return { events: page.events.map(toEvent), cursor: page.cursor ?? undefined };
    },

    async listGrantReads(grantId, cursor) {
      const params = new URLSearchParams(cursor ? { cursor } : {});
      const page = await request<{ events: WireEvent[]; cursor?: string | null }>("GET", `/admin/spaces/access-grants/${enc(grantId)}/reads${cursor ? `?${params}` : ""}`);
      return { events: page.events.map(toEvent), cursor: page.cursor ?? undefined };
    },

    async listApiClients() {
      return (await pageRows<WireApiClient, ApiClient>("/admin/api-clients", "api_clients", {}, toApiClient)).items;
    },

    pageApiClients: (query) => pageRows<WireApiClient, ApiClient>("/admin/api-clients", "api_clients", query, toApiClient),

    async listPermissions() {
      const answer = await request<{ permissions: { key: string; name: string; description?: string | null; category?: string | null }[] }>(
        "GET",
        "/admin/permissions",
      );
      return answer.permissions.map((p) => ({ key: p.key, name: p.name, description: p.description ?? "", category: p.category ?? "Other" }));
    },

    async getPermissionCatalog() {
      const answer = await request<{
        permissions: { key: string; name: string; description?: string | null; category?: string | null }[];
        templates?: { key: string; label: string; permissions: string[] }[];
      }>("GET", "/admin/permissions");
      return {
        permissions: answer.permissions.map((p) => ({ key: p.key, name: p.name, description: p.description ?? "", category: p.category ?? "Other" })),
        templates: answer.templates ?? [],
      };
    },

    async addTeamMember(did, template) {
      await request("POST", "/admin/users", { did, ...(template ? { template } : {}) });
    },

    async updateTeamPermissions(id, change) {
      await request("PATCH", `/admin/users/${enc(id)}/permissions`, {
        ...(change.grant.length ? { grant: change.grant } : {}),
        ...(change.revoke.length ? { revoke: change.revoke } : {}),
      });
    },

    async removeTeamMember(id) {
      await request("DELETE", `/admin/users/${enc(id)}`);
    },

    async transferOwnership(id) {
      await request("POST", "/admin/users/transfer-super", { target_user_id: id });
    },

    async listApiKeys() {
      return (await pageRows<WireApiKey, AdminApiKey>("/admin/api-keys", "api_keys", {}, toApiKey)).items;
    },

    pageApiKeys: (query) => pageRows<WireApiKey, AdminApiKey>("/admin/api-keys", "api_keys", query, toApiKey),

    async getXrpcProxy() {
      const proxy = await request<{ mode: string; nsids?: string[]; routing?: string }>("GET", "/admin/settings/xrpc-proxy");
      return { mode: proxy.mode, nsids: proxy.nsids ?? [], routing: proxy.routing ?? "authority" };
    },

    async setXrpcProxy(proxy) {
      await request("PUT", "/admin/settings/xrpc-proxy", { mode: proxy.mode, nsids: proxy.nsids, routing: proxy.routing });
    },

    async listScriptVariables() {
      // The docs say "a list of variable keys": accept bare strings or rows.
      const rows = await request<(string | { key: string; unreadable?: boolean; updated_at?: string; created_at?: string })[]>(
        "GET",
        "/admin/script-variables",
      );
      return rows.map((r) =>
        typeof r === "string"
          ? { key: r, unreadable: false }
          : { key: r.key, updatedAt: instant(r.updated_at) ?? instant(r.created_at), unreadable: r.unreadable === true },
      );
    },

    async countDeadLetters() {
      return (await request<{ count: number }>("GET", "/admin/dead-letters/count?resolved=false")).count;
    },

    async listDeadLetters(query = {}) {
      const params = new URLSearchParams({ limit: String(query.limit ?? 25) });
      params.set("resolved", query.status === "resolved" ? "true" : query.status === "all" ? "all" : "false");
      if (query.collection) params.set("collection", query.collection);
      if (query.cursor) params.set("cursor", query.cursor);
      const page = await request<{ dead_letters: WireDeadLetter[]; cursor?: string | null }>("GET", `/admin/dead-letters?${params}`);
      return { deadLetters: page.dead_letters.map(toDeadLetter), cursor: page.cursor ?? undefined };
    },

    async getDeadLetter(id) {
      const d = await request<WireDeadLetter & { record?: unknown }>("GET", `/admin/dead-letters/${enc(id)}`);
      return { ...toDeadLetter(d), record: d.record ?? null };
    },

    async retryDeadLetter(id) {
      await request("POST", `/admin/dead-letters/${enc(id)}/retry`);
    },

    async reindexDeadLetter(id) {
      await request("POST", `/admin/dead-letters/${enc(id)}/reindex`);
    },

    async dismissDeadLetter(id) {
      await request("POST", `/admin/dead-letters/${enc(id)}/dismiss`);
    },

    async bulkDeadLetters(action, target) {
      const body = "ids" in target ? { ids: target.ids } : { all: true, ...(target.collection ? { collection: target.collection } : {}) };
      const answer = await request<{ succeeded?: number; failed?: number; results?: { ok: boolean; error?: string }[] }>("POST", `/admin/dead-letters/bulk/${action}`, body);
      if (answer.succeeded === undefined) return { succeeded: "ids" in target ? target.ids.length : null, failed: 0, firstError: null };
      return { succeeded: answer.succeeded, failed: answer.failed ?? 0, firstError: answer.results?.find((r) => !r.ok)?.error ?? null };
    },

    async listScriptMetrics(window) {
      const response = await request<{
        enabled?: boolean;
        scripts: (WireMetricRow & { kind: string; layer: string; wall_ms: { p50: number | null; p95: number | null; max: number | null; mean: number | null }; guest_ms?: { mean: number | null }; host_ms_mean?: number | null })[];
      }>("GET", `/admin/metrics/scripts?window=${window}`);
      const scripts = response.scripts.map((row) => ({
        trigger: row.trigger,
        kind: row.kind,
        layer: row.layer,
        runs: row.runs,
        failures: Object.entries(row.outcomes).reduce((n, [outcome, count]) => (outcome === "ok" ? n : n + count), 0),
        p50Ms: row.wall_ms.p50,
        p95Ms: row.wall_ms.p95,
        maxMs: row.wall_ms.max,
        peakMemoryBytes: row.memory_peak_bytes.max,
        outcomes: row.outcomes,
        guestMeanMs: row.guest_ms?.mean ?? null,
        hostMeanMs: row.host_ms_mean ?? null,
      }));
      return { enabled: response.enabled !== false, scripts };
    },

    async getScriptSeries(trigger, window, step) {
      type Wire = WireMetricRow & {
        kind: string;
        layers?: string[];
        step: MetricsStep;
        retention_days?: number;
        wall_ms: { p50: number | null; p95: number | null; max: number | null; mean: number | null };
        guest_ms?: { mean: number | null };
        memory_peak_bytes: { max: number | null; mean?: number | null };
        prepare_ms_mean?: number | null;
        link_ms_mean?: number | null;
        allocate_ms_mean?: number | null;
        host_ms_mean?: number | null;
        settle_ms_mean?: number | null;
        teardown_ms_mean?: number | null;
        host_imports?: { name: string; calls: number; ms_mean: number }[];
        instructions_mean?: number | null;
        points?: { start: string; runs: number; outcomes: Record<string, number>; wall_ms: { p50: number | null; p95: number | null; max: number | null } }[];
      };
      let wire: Wire;
      try {
        wire = await request<Wire>("GET", `/admin/metrics/scripts/${enc(trigger)}?window=${window}&step=${step}`);
      } catch (cause) {
        if (cause instanceof AdminApiError && cause.kind === "not-found") return null;
        throw cause;
      }
      return {
        trigger: wire.trigger,
        kind: wire.kind,
        layers: wire.layers ?? [],
        step: wire.step ?? step,
        retentionDays: wire.retention_days,
        runs: wire.runs,
        outcomes: wire.outcomes,
        wallMs: wire.wall_ms,
        stages: {
          prepare: wire.prepare_ms_mean ?? null,
          link: wire.link_ms_mean ?? null,
          allocate: wire.allocate_ms_mean ?? null,
          guest: wire.guest_ms?.mean ?? null,
          host: wire.host_ms_mean ?? null,
          settle: wire.settle_ms_mean ?? null,
          teardown: wire.teardown_ms_mean ?? null,
        },
        hostImports: (wire.host_imports ?? []).map((i) => ({ name: i.name, calls: i.calls, meanMs: i.ms_mean })),
        memoryPeak: { max: wire.memory_peak_bytes.max, mean: wire.memory_peak_bytes.mean ?? null },
        instructionsMean: wire.instructions_mean ?? null,
        points: (wire.points ?? []).map((p) => ({ start: p.start, runs: p.runs, outcomes: p.outcomes, p50Ms: p.wall_ms.p50, p95Ms: p.wall_ms.p95, maxMs: p.wall_ms.max })),
      };
    },

    async listTeam() {
      const users = await request<{ id: string; did: string; is_super: boolean; permissions: string[]; created_at: string; last_used_at: string | null }[]>(
        "GET",
        "/admin/users",
      );
      return users.map((u) => ({ id: u.id, did: u.did, isSuper: u.is_super, permissions: u.permissions, createdAt: instant(u.created_at), lastUsedAt: instant(u.last_used_at) }));
    },

    async getCaller() {
      try {
        const me = await request<{ did: string; is_super: boolean; permissions: string[] }>("GET", "/admin/me");
        return { did: me.did, isSuper: me.is_super, permissions: me.permissions };
      } catch (cause) {
        if (cause instanceof AdminApiError && cause.status === 404) return null;
        throw cause;
      }
    },

    async getRunningVersion() {
      const config = await publicConfig();
      return typeof config.version === "string" && config.version ? config.version : null;
    },

    async backfillExecutor(nsid) {
      return (await backfillCollection(nsid)).executor;
    },

    backfillCollection,

    async listProjectEdits() {
      let project: { drift?: Omit<ProjectEdit, "exists">[] };
      try {
        project = await request("GET", "/admin/project");
      } catch (cause) {
        // 404 NoProject: nothing deployed. 409 ProjectFromFile: served from disk, never edited here.
        if (cause instanceof AdminApiError && (cause.status === 404 || cause.status === 409)) return null;
        throw cause;
      }
      // A release before HAP-548 doesn't report drift.
      if (!Array.isArray(project.drift)) return null;
      const drift = project.drift;
      const wants = (kind: string) => drift.some((e) => e.kind === kind);
      const [lexicons, scripts] = await Promise.all([
        wants("lexicon") ? request<{ id: string }[]>("GET", "/admin/lexicons") : [],
        wants("script") ? request<{ id: string }[]>("GET", "/admin/scripts") : [],
      ]);
      const present = new Set([...lexicons.map((l) => `lexicon:${l.id}`), ...scripts.map((s) => `script:${s.id}`)]);
      return drift
        .map((e): ProjectEdit => ({
          kind: e.kind,
          id: e.id,
          path: e.path,
          key: e.key ?? [],
          at: e.at,
          by: e.by,
          // A network lexicon or labeler edit takes it out of the file; a lexicon or script edit may delete it.
          exists: e.kind === "lexicon" || e.kind === "script" ? present.has(`${e.kind}:${e.id}`) : false,
        }))
        .sort((a, b) => b.at.localeCompare(a.at));
    },

    knownPlanLimit(limit) {
      return knownLimits.get(limit);
    },

    async listLabelers() {
      const labelers = await request<{ did: string; status: string; created_at: string; updated_at: string; cursor?: string | number | null; declared?: boolean }[]>(
        "GET",
        "/admin/labelers",
      );
      return labelers.map((l) => ({
        did: l.did,
        status: l.status,
        createdAt: instant(l.created_at),
        updatedAt: instant(l.updated_at),
        cursor: l.cursor ?? null,
        declared: l.declared ?? false,
      }));
    },

    async listPlugins() {
      const answer = await request<{ plugins: WirePlugin[]; encryption_configured?: boolean }>("GET", "/admin/plugins");
      return { plugins: answer.plugins.map(toInstalled), encryptionConfigured: answer.encryption_configured ?? true };
    },

    async listPluginCatalogue() {
      const answer = await request<{ plugins: WireCatalogue[] }>("GET", "/admin/plugins/official");
      return answer.plugins.map(toCatalogue);
    },

    async previewPlugin(origin) {
      return toPreview(await request<WirePreview>("POST", "/admin/plugins/preview", originBody(origin)));
    },

    async installPlugin(origin, accepted, previewDigest) {
      return toInstalled(await request<WirePlugin>("POST", "/admin/plugins", { ...originBody(origin), ...acceptanceBody(accepted), ...previewedBody(previewDigest) }));
    },

    async reloadPlugin(id, input = {}) {
      const r = input.registry;
      const body = {
        ...(r
          ? {
              registry: {
                ...(r.channel ? { channel: r.channel } : {}),
                ...(r.version ? { version: r.version } : {}),
                ...(r.expectedVersion ? { expected_version: r.expectedVersion } : {}),
              },
            }
          : {}),
        ...(input.accepted ? acceptanceBody(input.accepted) : {}),
        ...previewedBody(input.previewDigest),
      };
      return toInstalled(await request<WirePlugin>("POST", `/admin/plugins/${enc(id)}/reload`, Object.keys(body).length ? body : undefined));
    },

    async checkPluginUpdate(id) {
      return toInstalled(await request<WirePlugin>("POST", `/admin/plugins/${enc(id)}/check-update`));
    },

    async removePlugin(id, { force = false, lexicons = {} } = {}) {
      const query = disposalQuery(lexicons);
      if (force) query.set("force", "true");
      let response: Response;
      try {
        response = await options.send({ method: "DELETE", path: `/admin/plugins/${enc(id)}`, query: query.size ? query : undefined });
      } catch (cause) {
        if (cause instanceof AdminApiError) throw cause;
        throw new AdminApiError("network", "The instance didn't answer.");
      }
      if (response.status === 204) return { removed: [id] };
      const body = (await response.json().catch(() => ({}))) as { error?: string; message?: string; dependents?: string[]; lexicons?: string[]; removed?: string[] };
      if (response.ok) return { removed: body.removed ?? [id] };
      if (response.status === 409 && body.dependents) {
        throw new AdminApiError("invalid", `Other plugins depend on it: ${body.dependents.join(", ")}.`, {
          status: 409,
          code: "HasDependents",
          issues: body.dependents.map((d) => ({ path: d, message: "depends on it", severity: "error" as const })),
        });
      }
      if (response.status === 409 && body.lexicons) {
        throw new AdminApiError("invalid", `Choose whether to keep or remove ${body.lexicons.join(", ")}.`, {
          status: 409,
          code: "LexiconsUndecided",
          issues: body.lexicons.map((l) => ({ path: l, message: "needs a choice", severity: "error" as const })),
        });
      }
      throw new AdminApiError(kindForStatus(response.status), body.message ?? body.error ?? `The instance answered ${response.status}.`, { status: response.status });
    },

    async getPluginSecrets(id) {
      return (await request<{ secrets: Record<string, string> }>("GET", `/admin/plugins/${enc(id)}/secrets`)).secrets;
    },

    async setPluginSecrets(id, secrets) {
      await request("PUT", `/admin/plugins/${enc(id)}/secrets`, { secrets });
    },

    async getPluginAllowedHosts(id) {
      return (await request<{ hosts: string[] }>("GET", `/admin/plugins/${enc(id)}/allowed-hosts`)).hosts;
    },

    async setPluginAllowedHosts(id, hosts) {
      await request("PUT", `/admin/plugins/${enc(id)}/allowed-hosts`, { hosts });
    },

    async releaseDroppedLexicons(id, lexicons) {
      await request("POST", `/admin/plugins/${enc(id)}/dropped-lexicons?${disposalQuery(lexicons)}`);
    },

    async getPluginSettings(id) {
      try {
        return toSettings(await request<{ definitions?: WireSetting[]; stored?: Record<string, unknown> }>("GET", `/admin/plugins/${enc(id)}/settings`));
      } catch (cause) {
        if (cause instanceof AdminApiError && cause.status === 404) return { definitions: [], stored: {} };
        throw cause;
      }
    },

    async setPluginSettings(id, values) {
      return toSettings(await request<{ definitions?: WireSetting[]; stored?: Record<string, unknown> }>("PUT", `/admin/plugins/${enc(id)}/settings`, { values }));
    },

    async listPublishingRules() {
      const overview = await request<{
        rules: {
          id: string;
          pattern: string;
          auto_publish: boolean;
          linked_repo_id?: string | null;
          target: { kind: string; did: string | null; handle: string | null; available: boolean; unavailable_reason: string | null };
        }[];
        lexicons: { rule_id: string | null }[];
      }>("GET", "/admin/lexicon-publishing");
      return overview.rules.map((r) => ({
        id: r.id,
        pattern: r.pattern,
        autoPublish: r.auto_publish,
        target: { kind: r.target.kind, did: r.target.did, handle: r.target.handle, available: r.target.available, reason: r.target.unavailable_reason },
        lexicons: overview.lexicons.filter((l) => l.rule_id === r.id).length,
        linkedRepoId: r.linked_repo_id ?? null,
      }));
    },

    async listPublishTargets() {
      const overview = await request<{
        targets: { kind: string; linked_repo_id: string | null; did: string | null; handle: string | null; available: boolean; unavailable_reason: string | null; can_unpublish?: boolean }[];
      }>("GET", "/admin/lexicon-publishing");
      return overview.targets.map((t) => ({
        kind: t.kind,
        linkedRepoId: t.linked_repo_id,
        did: t.did,
        handle: t.handle,
        available: t.available,
        reason: t.unavailable_reason,
        canUnpublish: t.can_unpublish ?? true,
      }));
    },

    async listOrphanedPublications() {
      const overview = await request<{ orphans?: { nsid: string; did: string | null }[] }>("GET", "/admin/lexicon-publishing");
      return (overview.orphans ?? []).flatMap((o) => (o.did ? [{ nsid: o.nsid, did: o.did }] : []));
    },

    async unpublishLexicon(nsid) {
      await request("POST", "/admin/lexicon-publishing/unpublish", { nsid });
    },

    async createPublishingRule(input) {
      await request("POST", "/admin/lexicon-publishing/rules", {
        pattern: input.pattern,
        target_kind: input.targetKind,
        ...(input.targetKind === "linked_repo" ? { linked_repo_id: input.linkedRepoId } : {}),
        auto_publish: input.autoPublish ?? false,
      });
    },

    async updatePublishingRule(id, input) {
      await request("PATCH", `/admin/lexicon-publishing/rules/${enc(id)}`, {
        ...(input.targetKind ? { target_kind: input.targetKind } : {}),
        ...(input.linkedRepoId !== undefined ? { linked_repo_id: input.linkedRepoId } : {}),
        ...(input.autoPublish !== undefined ? { auto_publish: input.autoPublish } : {}),
      });
    },

    async deletePublishingRule(id) {
      await request("DELETE", `/admin/lexicon-publishing/rules/${enc(id)}`);
    },

    async listSpaces(query = {}) {
      const params = new URLSearchParams({ limit: String(query.limit ?? 25) });
      if (query.cursor) params.set("cursor", query.cursor);
      try {
        const page = await request<{ spaces: WireSpace[]; cursor?: string | null }>("GET", `/admin/spaces?${params}`);
        return { spaces: page.spaces.map(toSpace), cursor: page.cursor ?? undefined };
      } catch (cause) {
        // Spaces off (404 FeatureDisabled), or the inspector off (403 SpaceInspectorDisabled):
        // a setting of the instance, not a refusal of this viewer.
        if (cause instanceof AdminApiError && (cause.code === "FeatureDisabled" || cause.code === "SpaceInspectorDisabled")) {
          return { spaces: [], unavailable: cause.message };
        }
        throw cause;
      }
    },

    async getSpace(id) {
      const detail = await request<{ space: WireSpace; members: { did: string; read: boolean; write: boolean }[]; collections: { collection: string; count: number }[] }>(
        "GET",
        `/admin/spaces/${enc(id)}`,
      );
      return { space: toSpace(detail.space), members: detail.members, collections: detail.collections };
    },

    getSpaceIdentity: (id) => request<SpaceIdentity>("GET", `/admin/spaces/${enc(id)}/identity`),

    async listRetiredSpaces() {
      const w = await request<{ count: number; spaces?: WireRetiredSpace[] }>("GET", "/admin/spaces/retired-policies");
      return {
        count: w.count,
        spaces:
          w.spaces?.map((sp) => ({
            id: sp.id,
            uri: sp.uri,
            type: sp.spaceType,
            key: sp.skey,
            creatorDid: sp.creatorDid,
            readPolicy: toSpaceRule(sp.readPolicy),
            writePolicy: toSpaceRule(sp.writePolicy),
            allowedApps: sp.appAccess?.allowed ?? null,
          })) ?? null,
      };
    },

    async convertSpace(id, to, managingApp) {
      const w = await request<{ droppedAllowedApps?: string[] }>("POST", `/admin/spaces/${enc(id)}/convert`, { to, ...(managingApp ? { managingApp } : {}) });
      return { droppedAllowedApps: w.droppedAllowedApps ?? null };
    },

    async getInspector() {
      const w = await request<{ enabled: boolean; default_grant_minutes: number; max_grant_minutes: number }>("GET", "/admin/spaces/inspector");
      return { enabled: w.enabled, defaultMinutes: w.default_grant_minutes, maxMinutes: w.max_grant_minutes };
    },

    async getSpaceAccess(id) {
      const w = await request<{ grant: WireGrant | null }>("GET", `/admin/spaces/${enc(id)}/access`);
      return w.grant ? toGrant(w.grant) : null;
    },

    async getAccountAccess(did) {
      const w = await request<{ grant: WireGrant | null }>("GET", `/admin/accounts/${enc(did)}/access`);
      return w.grant ? toGrant(w.grant) : null;
    },

    async requestAccess({ scope, target, reason, minutes }) {
      return toGrant(await request<WireGrant>("POST", "/admin/spaces/access-grants", { scope, target, reason, duration_minutes: minutes }));
    },

    async endAccess(grantId) {
      await request("DELETE", `/admin/spaces/access-grants/${enc(grantId)}`);
    },

    async listSpaceRecords(id, query = {}) {
      const params = new URLSearchParams({ limit: String(query.limit ?? 20) });
      if (query.collection) params.set("collection", query.collection);
      if (query.repo) params.set("repo", query.repo);
      if (query.cursor) params.set("cursor", query.cursor);
      const w = await request<{ records: WireSpaceRecord[]; cursor?: string | null }>("GET", `/admin/spaces/${enc(id)}/records?${params}`);
      return { records: w.records.map(toSpaceRecord), cursor: w.cursor ?? undefined };
    },

    async spaceBlob(id, cid) {
      const response = await options.send({ method: "GET", path: `/admin/spaces/${enc(id)}/blob`, query: new URLSearchParams({ cid }) }).catch((cause: unknown) => {
        throw cause instanceof AdminApiError ? cause : new AdminApiError("network", "The instance didn't answer.");
      });
      if (!response.ok) {
        const wire = (await response.json().catch(() => ({}))) as { error?: string; message?: string };
        throw new AdminApiError(kindForStatus(response.status), wire.message ?? `The instance answered ${response.status}.`, { status: response.status, code: wire.message ? wire.error : undefined });
      }
      return await response.blob();
    },

    async listAccountSpaces(did) {
      const w = await request<{ spaces: { space: WireSpace; record_count: number }[] }>("GET", `/admin/accounts/${enc(did)}/spaces`);
      return w.spaces.map((entry) => ({ space: toSpace(entry.space), recordCount: entry.record_count }));
    },

    async listAccountSpaceRecords(did, query = {}) {
      const params = new URLSearchParams({ limit: String(query.limit ?? 20) });
      if (query.cursor) params.set("cursor", query.cursor);
      const w = await request<{ records: (WireSpaceRecord & { space_id: string; space_uri: string })[]; cursor?: string | null }>("GET", `/admin/accounts/${enc(did)}/space-records?${params}`);
      return { records: w.records.map((r) => ({ ...toSpaceRecord(r), spaceId: r.space_id, spaceUri: r.space_uri })), cursor: w.cursor ?? undefined };
    },

    getSpaceHandoff: (id) => request<SpaceHandoffStatus>("GET", `/admin/spaces/${enc(id)}/handoff`),

    spaceIdentity: options.reauthSignIn ? spaceIdentityActions(options.reauthSignIn) : spaceIdentityUnavailable(),

    identitySetup: options.identityModes ? identitySetup() : notYet(),

    async getServiceIdentity() {
      const identity = await request<{ mode: string; did: string | null; attached_account_did: string | null; setup_complete: boolean; updated_at: string | null } | null>(
        "GET",
        "/admin/service-identity",
      );
      // An instance with no identity set up answers a bare null.
      if (!identity) return null;
      return {
        mode: identity.mode,
        did: identity.did,
        attachedAccountDid: identity.attached_account_did,
        setupComplete: identity.setup_complete,
        updatedAt: instant(identity.updated_at),
      };
    },

    async listServiceEntries() {
      const entries = await request<{ id: number; fragment_id: string; service_type: string; access_mode: string }[]>("GET", "/admin/service-entries");
      return entries.map((e) => ({ id: String(e.id), fragment: e.fragment_id, type: e.service_type, access: asAccess(e.access_mode) }));
    },

    async resolveIdentity(identifier, options) {
      const answer = await request<{ did: string; handle?: string | null; display_name?: string | null }>(
        "GET",
        `/admin/identity/resolve?identifier=${encodeURIComponent(identifier.trim().replace(/^@/, ""))}${options?.profile ? "&profile=true" : ""}`,
      );
      return { did: answer.did, handle: answer.handle ?? null, ...(answer.display_name?.trim() ? { displayName: answer.display_name.trim() } : {}) };
    },

    async createServiceEntry(input) {
      // Stored with its "#", as HappyView's own dashboard sends it.
      const fragment = input.fragment.trim();
      await request("POST", "/admin/service-entries", { fragment_id: fragment.startsWith("#") ? fragment : `#${fragment}`, service_type: input.type.trim() });
    },

    async deleteServiceEntry(id) {
      await request("DELETE", `/admin/service-entries/${enc(id)}`);
    },

    async serviceEntryXrpcs(id) {
      return request<string[]>("GET", `/admin/service-entries/${enc(id)}/xrpcs`);
    },

    async setServiceEntryAccess(id, access) {
      await request("PUT", `/admin/service-entries/${enc(id)}`, { access_mode: access });
    },

    async bindServiceEntryXrpcs(id, add, remove) {
      // Removes first: a failure part-way leaves the list narrower, never wider (review, Dec 3).
      if (remove.length) await request("DELETE", `/admin/service-entries/${enc(id)}/xrpcs`, { lexicon_ids: remove });
      if (add.length) await request("POST", `/admin/service-entries/${enc(id)}/xrpcs`, { lexicon_ids: add });
    },

    async syncPlc() {
      await request("POST", "/admin/service-entries/sync-plc");
    },

    async requestSyncCode() {
      await request("POST", "/admin/service-entries/sync-plc/request");
    },

    async submitSyncCode(token) {
      await request("POST", "/admin/service-entries/sync-plc/submit", { token });
    },

    async listVerificationMethods() {
      const methods = await request<{ id: string; fragment_id: string; key_type: string; public_key_multibase: string; created_at: string }[]>(
        "GET",
        "/admin/verification-methods",
      );
      return methods.map((m) => ({ id: m.id, fragment: m.fragment_id, keyType: m.key_type, publicKey: m.public_key_multibase, createdAt: instant(m.created_at) }));
    },
    async createVerificationMethod(name) {
      const m = await request<{ id: string; fragment_id: string; key_type: string; public_key_multibase: string; created_at: string }>("POST", "/admin/verification-methods", {
        fragment_id: `#${name.replace(/^#/, "")}`,
      });
      return { id: m.id, fragment: m.fragment_id, keyType: m.key_type, publicKey: m.public_key_multibase, createdAt: instant(m.created_at) };
    },
    async deleteVerificationMethod(name) {
      await request("DELETE", `/admin/verification-methods/${enc(name.replace(/^#/, ""))}`);
    },

    async listIngestMetrics(window) {
      const response = await request<{
        enabled?: boolean;
        collections: {
          collection: string;
          action: string;
          records: number;
          records_per_s: number;
          record_ms: { p50: number | null; p95: number | null };
          script_share: number | null;
          failed: number;
          timeouts?: number;
          dead_lettered?: number;
        }[];
      }>("GET", `/admin/metrics/ingest?window=${window}`);
      const rows = response.collections.map((c) => ({
        collection: c.collection,
        action: c.action,
        records: c.records,
        perSecond: c.records_per_s,
        p50Ms: c.record_ms.p50,
        p95Ms: c.record_ms.p95,
        scriptShare: c.script_share,
        failed: c.failed,
        timeouts: c.timeouts,
        deadLettered: c.dead_lettered,
      }));
      return { enabled: response.enabled !== false, rows };
    },

    async getTotals() {
      const stats = await request<{ total_records: number; collections: { collection?: string; count?: number }[] }>("GET", "/admin/stats");
      const byCollection = stats.collections
        .filter((c): c is { collection: string; count: number } => typeof c?.collection === "string" && typeof c.count === "number")
        .map((c) => ({ collection: c.collection, count: c.count }));
      return { records: stats.total_records, collections: stats.collections.length, byCollection };
    },

    getRequestSeries: (query) => readSeries(request, "/admin/metrics/xrpc", query, "methods", "requests"),
    getDeliveredSeries: (query) => readSeries(request, "/admin/metrics/delivered", query, "origins", "records"),

    async setScriptVariable(key, value) {
      await request("POST", "/admin/script-variables", { key, value });
    },

    async deleteScriptVariable(key) {
      await request("DELETE", `/admin/script-variables/${enc(key)}`);
    },

    async createApiKey(name, permissions) {
      const created = await request<{ id: string; name: string; key: string; key_prefix: string; permissions: string[] }>("POST", "/admin/api-keys", {
        name,
        permissions,
      });
      return {
        key: { id: created.id, name: created.name, prefix: created.key_prefix, permissions: created.permissions, createdAt: new Date().toISOString(), lastUsedAt: null, revokedAt: null },
        secret: created.key,
      };
    },

    async revokeApiKey(id) {
      await request("DELETE", `/admin/api-keys/${enc(id)}`);
    },

    async addLabeler(did) {
      await request("POST", "/admin/labelers", { did });
    },

    async setLabelerPaused(did, paused) {
      await request("PATCH", `/admin/labelers/${enc(did)}`, { status: paused ? "paused" : "active" });
    },

    async removeLabeler(did) {
      await request("DELETE", `/admin/labelers/${enc(did)}`);
    },

    async listScriptLanguages() {
      return request<string[]>("GET", "/admin/scripts/languages");
    },

    async getEditorDeclarations(language) {
      // The answer carries an ETag: revalidate on every call, so an unchanged rendering is a 304.
      const wire = await request<{ files?: DeclarationFile[] }>("GET", `/admin/editor/declarations?language=${enc(language)}`, undefined, { cache: "no-cache" });
      return wire?.files ?? [];
    },

    async saveScript(input) {
      await request("POST", "/admin/scripts", {
        id: input.id,
        script_type: input.language,
        body: input.body,
        ...(input.description ? { description: input.description } : {}),
      });
    },

    async updateScript(id, patch) {
      await request("PATCH", `/admin/scripts/${enc(id)}`, {
        ...(patch.language !== undefined ? { script_type: patch.language } : {}),
        ...(patch.body !== undefined ? { body: patch.body } : {}),
        ...(patch.description !== undefined ? { description: patch.description } : {}),
      });
    },

    async deleteScript(id) {
      await request("DELETE", `/admin/scripts/${enc(id)}`);
    },

    async startBackfill(input) {
      const created = await request<{ id: string }>("POST", "/admin/backfill", {
        ...(input.collection ? { collection: input.collection } : {}),
        ...(input.dids && input.dids.length > 0 ? { dids: input.dids } : {}),
        ...(input.source ? { source: input.source } : {}),
        ...(input.relayCursor ? { relay_cursor: input.relayCursor } : {}),
      });
      return { jobId: created.id };
    },

    async createApiClient(input) {
      const created = await request<{ id: string; client_key: string; client_secret: string | null; name: string; client_id_url: string }>(
        "POST",
        "/admin/api-clients",
        {
          name: input.name,
          client_id_url: input.clientIdUrl,
          client_uri: input.clientUri,
          redirect_uris: input.redirectUris,
          ...(input.scopes ? { scopes: input.scopes } : {}),
          client_type: input.type,
          ...(input.type === "public" && input.allowedOrigins?.length ? { allowed_origins: input.allowedOrigins } : {}),
          ...(options.spaceConsent && input.requireSpaceConsent !== undefined ? { require_space_consent: input.requireSpaceConsent } : {}),
          ...(input.rateLimit && (input.rateLimit.mode !== "off" || options.rateLimitOff) ? rateLimitBody(input.rateLimit, options.rateLimitOff ?? false) : {}),
        },
      );
      return {
        client: {
          id: created.id,
          key: created.client_key,
          name: created.name,
          clientUri: input.clientUri,
          clientIdUrl: created.client_id_url,
          scopes: input.scopes || "atproto",
          rateLimitCapacity: input.rateLimit?.mode === "custom" ? input.rateLimit.capacity : null,
          rateLimitRefill: input.rateLimit?.mode === "custom" ? input.rateLimit.refill : null,
          rateLimitEnabled: options.rateLimitOff ? input.rateLimit?.mode !== "off" : undefined,
          redirectUris: input.redirectUris,
          type: input.type,
          active: true,
          createdAt: new Date().toISOString(),
          builtin: false,
          spaceConsent: options.spaceConsent ? (input.requireSpaceConsent ?? false) : undefined,
          allowedOrigins: input.type === "public" ? (input.allowedOrigins ?? []) : undefined,
        },
        secret: created.client_secret ?? null,
      };
    },

    async deleteApiClient(id) {
      await request("DELETE", `/admin/api-clients/${enc(id)}`);
    },

    async setApiClientSpaceConsent(id, required) {
      await request("PUT", `/admin/api-clients/${enc(id)}`, { require_space_consent: required });
    },

    async getFeatures(options = {}) {
      if (options.fresh) configCache.read = null;
      try {
        const config = await publicConfig();
        const features = (config.features ?? {}) as Record<string, unknown>;
        const flag = (v: unknown) => (typeof v === "boolean" ? v : undefined);
        return { spaces: flag(features.spaces), spaceInspector: flag(features.space_inspector), platformManaged: flag(config.platform_managed) };
      } catch {
        return {};
      }
    },

    async getInstanceInfo() {
      const config = await publicConfig();
      const said = (value: unknown) => (typeof value === "string" && value ? value : null);
      return {
        version: said(config.version),
        publicUrl: said(config.public_url),
        database: said(config.database_backend),
        jetstreamUrl: said(config.jetstream_url),
        relayUrl: said(config.relay_url),
        plcUrl: said(config.plc_url),
        configErrors: Array.isArray(config.configErrors) ? config.configErrors.filter((e): e is string => typeof e === "string" && e !== "") : [],
      };
    },

    async getUpdateStatus() {
      type WireOffer = { version: string; channel: string; releaseUrl?: string | null; upgradeGuideUrl?: string | null; severity?: string } | null;
      const offer = (w: WireOffer) =>
        w && { version: w.version, channel: w.channel, releaseUrl: w.releaseUrl ?? null, upgradeGuideUrl: w.upgradeGuideUrl ?? null, severity: w.severity === "security" ? ("security" as const) : ("routine" as const) };
      const w = await request<Omit<UpdateStatus, "available" | "otherLine"> & { available: WireOffer; otherLine: WireOffer }>("GET", "/admin/update-status");
      return { ...w, available: offer(w.available), otherLine: offer(w.otherLine), checkedAt: instant(w.checkedAt) };
    },

    async getIngestStatus() {
      const w = await request<{ paused?: unknown; reason?: unknown }>("GET", "/admin/ingest");
      return { paused: w.paused === true, invalid: w.reason === "invalid_value" };
    },

    telemetry: (() => {
      type Wire = {
        mode: TelemetrySettings["mode"];
        contact: string | null;
        lexicon_names: boolean;
        lexicon_structure: boolean;
        lexicon_documents: boolean;
        collector_url: string;
        prompted: boolean;
        managed?: boolean;
      };
      const path = "/admin/settings/telemetry";
      const settings = (w: Wire): TelemetrySettings => ({
        mode: w.mode,
        contact: w.contact,
        lexiconNames: w.lexicon_names,
        lexiconStructure: w.lexicon_structure,
        lexiconDocuments: w.lexicon_documents,
        collectorUrl: w.collector_url,
        prompted: w.prompted,
        managed: w.managed === true,
      });
      return {
        get: async () => settings(await request<Wire>("GET", path)),
        update: async (change) =>
          settings(
            await request<Wire>("PUT", path, {
              mode: change.mode,
              contact: change.contact,
              lexicon_names: change.lexiconNames,
              lexicon_structure: change.lexiconStructure,
              lexicon_documents: change.lexiconDocuments,
            }),
          ),
        dismiss: async () => settings(await request<Wire>("POST", `${path}/dismiss`)),
        preview: () => request<unknown>("GET", `${path}/preview`),
        async send() {
          const w = await request<{ benchmarks: { cohort_size?: unknown } | null }>("POST", `${path}/send`);
          return { cohortSize: typeof w.benchmarks?.cohort_size === "number" ? w.benchmarks.cohort_size : null };
        },
      };
    })(),

    async getRateLimitDefaults() {
      try {
        const config = await publicConfig();
        const capacity = config.default_rate_limit_capacity;
        const refill = config.default_rate_limit_refill_rate;
        return typeof capacity === "number" && typeof refill === "number" ? { capacity, refill } : null;
      } catch {
        // Only a label's detail: without it the choice still reads "Instance default".
        return null;
      }
    },

    async updateApiClient(id, patch) {
      if (patch.rateLimit?.mode === "off" && !options.rateLimitOff) throw new AdminApiError("invalid", "This instance's release can't turn a client's rate limit off.", { status: 400 });
      await request("PUT", `/admin/api-clients/${enc(id)}`, {
        ...(patch.name !== undefined ? { name: patch.name } : {}),
        ...(patch.clientUri !== undefined ? { client_uri: patch.clientUri } : {}),
        ...(patch.redirectUris !== undefined ? { redirect_uris: patch.redirectUris } : {}),
        ...(patch.scopes !== undefined ? { scopes: patch.scopes } : {}),
        // An empty list clears them, so any origin is allowed again.
        ...(patch.allowedOrigins !== undefined ? { allowed_origins: patch.allowedOrigins.length ? patch.allowedOrigins : null } : {}),
        ...(patch.rateLimit ? rateLimitBody(patch.rateLimit, options.rateLimitOff ?? false) : {}),
      });
    },

    async setApiClientActive(id, active) {
      await request("PUT", `/admin/api-clients/${enc(id)}`, { is_active: active });
    },

    async listOAuthKeys() {
      const answer = await request<{ keys: { kid: string; status: OAuthKey["status"]; created_at: string; activates_at: string | null; session_count: number }[] }>(
        "GET",
        "/admin/oauth/instance-key",
      );
      return answer.keys.map((k) => ({ kid: k.kid, status: k.status, createdAt: instant(k.created_at), activatesAt: instant(k.activates_at), sessionCount: k.session_count }));
    },

    async rotateOAuthKey(immediate) {
      return toRotation(await request<WireRotation>("POST", "/admin/oauth/instance-key/rotate", immediate ? { immediate: true } : {}));
    },

    async listClientSecrets(clientId) {
      const answer = await request<{ secrets: WireSecret[] }>("GET", `${clientPath(clientId)}/secrets`);
      return answer.secrets.map(toSecret);
    },

    async addClientSecret(clientId, label) {
      const { client_secret, ...secret } = await request<WireSecret & { client_secret: string }>("POST", `${clientPath(clientId)}/secrets`, { label });
      return { secret: toSecret(secret), value: client_secret };
    },

    async revokeClientSecret(clientId, secretId) {
      const r = await request<{ revoked: boolean; active_secrets: number }>("DELETE", `${clientPath(clientId)}/secrets/${enc(secretId)}`);
      return { alreadyRevoked: !r.revoked, activeSecrets: r.active_secrets };
    },

    async listClientSigningKeys(clientId) {
      const answer = await request<{ keys: WireSigningKey[]; jwks_uri: string }>("GET", `${clientPath(clientId)}/auth-keys`);
      return { keys: answer.keys.map(toSigningKey), jwksUri: answer.jwks_uri };
    },

    async generateClientSigningKey(clientId) {
      const key = await request<{ kid: string; jwks_uri: string }>("POST", `${clientPath(clientId)}/auth-key`);
      return { kid: key.kid, jwksUri: key.jwks_uri };
    },

    async rotateClientSigningKey(clientId, takeover) {
      return toRotation(await request<WireRotation>("POST", `${clientPath(clientId)}/auth-key/rotate`, { immediate: takeover === "immediate" }));
    },

    async revokeClientSigningKey(clientId, kid) {
      const r = await request<{ sessions_destroyed: number }>("DELETE", `${clientPath(clientId)}/auth-key/${enc(kid)}`);
      return { sessionsDestroyed: r.sessions_destroyed };
    },

    async removeClientSigningKeys(clientId) {
      const r = await request<{ revoked: number; sessions_destroyed: number }>("DELETE", `${clientPath(clientId)}/auth-keys`);
      return { removed: r.revoked, sessionsDestroyed: r.sessions_destroyed };
    },

    async checkClientConfidentiality(clientId) {
      const r = await request<{ confidential: boolean; reason: string; checked_at: string }>("POST", `${clientPath(clientId)}/auth-key/recheck`);
      return { confidential: r.confidential, reason: r.reason, checkedAt: instant(r.checked_at) };
    },

    async revokeOAuthKey(kid) {
      const r = await request<{ sessions_destroyed: number }>("DELETE", `/admin/oauth/instance-key/${enc(kid)}`);
      return { sessionsDestroyed: r?.sessions_destroyed ?? 0 };
    },

    async listDomains() {
      const rows = await request<WireDomain[]>("GET", "/admin/domains");
      return rows.map(toDomain);
    },

    async addDomain(url) {
      return toDomain(await request<WireDomain>("POST", "/admin/domains", { url }));
    },

    async removeDomain(id) {
      await request("DELETE", `/admin/domains/${enc(id)}`);
    },

    async setPrimaryDomain(id) {
      await request("POST", `/admin/domains/${enc(id)}/primary`);
    },

    async listLinkedRepos() {
      return (await pageRows<WireLinkedRepo, LinkedRepo>("/admin/linked-repos", "linked_repos", {}, toLinkedRepo)).items;
    },

    pageLinkedRepos: (query) => pageRows<WireLinkedRepo, LinkedRepo>("/admin/linked-repos", "linked_repos", query, toLinkedRepo),

    async createLinkedRepo(input) {
      return toLinkedRepo(
        await request<WireLinkedRepo>("POST", "/admin/linked-repos", {
          ...(input.handle ? { handle: input.handle } : {}),
          ...(input.reason ? { reason: input.reason } : {}),
          scopes: input.scopes,
        }),
      );
    },

    async authorizeLinkedRepo(id) {
      return (await request<{ authorize_url: string }>("POST", `/admin/linked-repos/${enc(id)}/authorize`)).authorize_url;
    },

    async mintLinkedRepoInvite(id, expiresInSecs) {
      const r = await request<{ invite_url: string; expires_at: string }>(
        "POST",
        `/admin/linked-repos/${enc(id)}/invite`,
        expiresInSecs ? { expires_in: expiresInSecs } : {},
      );
      return { url: r.invite_url, expiresAt: instant(r.expires_at) };
    },

    async listLinkedRepoInvites(id) {
      const answer = await request<{ invites: { invite_id: string; expires_at: string }[] }>("GET", `/admin/linked-repos/${enc(id)}/invites`);
      return answer.invites.map((i) => ({ id: i.invite_id, expiresAt: instant(i.expires_at) }));
    },

    async revokeLinkedRepoInvite(id, inviteId) {
      await request("DELETE", `/admin/linked-repos/${enc(id)}/invites/${enc(inviteId)}`);
    },

    async deleteLinkedRepo(id) {
      await request("DELETE", `/admin/linked-repos/${enc(id)}`);
    },

    async listSettings() {
      return request<InstanceSetting[]>("GET", "/admin/settings");
    },

    async setSetting(key, value) {
      await request("PUT", `/admin/settings/${enc(key)}`, { value });
    },

    async deleteSetting(key) {
      await request("DELETE", `/admin/settings/${enc(key)}`);
    },

    async getDbInfo() {
      const r = await request<{ backend: string; server_max_connections: number | null; main_pool_size: number; backfill_pool_size: number; restart_recommended: boolean }>(
        "GET",
        "/admin/settings/db-info",
      );
      return {
        backend: r.backend,
        serverMaxConnections: r.server_max_connections,
        mainPoolSize: r.main_pool_size,
        backfillPoolSize: r.backfill_pool_size,
        restartRecommended: r.restart_recommended,
      };
    },

    async getCallerBudgets() {
      const r = await request<{ chosen: CallerBudgets["chosen"]; effective: CallerBudgets["effective"]; trusted_proxies_configured: boolean }>("GET", "/admin/settings/caller-budgets");
      return { chosen: r.chosen, effective: r.effective, trustedProxies: r.trusted_proxies_configured };
    },

    async uploadLogo(file) {
      await request("PUT", "/admin/settings/logo", undefined, { body: await multipart("logo", file) });
    },

    async removeLogo() {
      await request("DELETE", "/admin/settings/logo");
    },

    async setFeatureFlag(key, enabled) {
      try {
        await request("PUT", `/admin/feature-flags/${enc(key)}`, { enabled });
      } catch (cause) {
        // Releases before happyview#608 have no flag route: a flag is its setting there.
        if (!(cause instanceof AdminApiError && (cause.status === 404 || cause.status === 405))) throw cause;
        await request("PUT", `/admin/settings/${enc(key)}`, { value: enabled ? "true" : "false" });
      }
    },

    async listFeatureFlags() {
      return request<FeatureFlag[]>("GET", "/admin/feature-flags");
    },

    async getDatabaseStatus() {
      return toDatabaseStatus(await request<WireDatabaseStatus>("GET", "/admin/database/status"));
    },

    async scheduleVacuum(scheduled) {
      await request(scheduled ? "POST" : "DELETE", "/admin/database/vacuum/schedule");
    },

    async retrainCompression(collection) {
      const r = await request<{ dict_id: number }>("POST", "/admin/storage/retrain", { collection });
      return { dictId: r.dict_id };
    },

    async getJetstreamStatus() {
      const r = await request<WireJetstream>("GET", "/admin/jetstream/status");
      return {
        protocol: r.protocol === "v1" || r.protocol === "v2" ? r.protocol : null,
        host: r.host,
        connected: r.connected,
        compression: r.compression,
        dictionaryId: r.dictionary_id,
        appliedSeq: r.applied_seq,
        appliedTimeUs: r.applied_time_us,
        lagMs: r.lag_ms,
        workerQueueDepths: r.worker_queue_depths ?? [],
        nowMs: r.now_ms,
        workerBusySinceMs: r.worker_busy_since_ms ?? [],
      };
    },

    async getScript(id) {
      const [script, stats] = await Promise.all([request<WireScript>("GET", `/admin/scripts/${enc(id)}`), metrics()]);
      return { ...toScript(script, statsFor(id, stats)), body: script.body ?? "" };
    },

    async listDerelictHooks() {
      const rows = await optional(request<{ trigger_id: string; plugin_id: string; hook: string; reason: string; path?: string | null }[]>("GET", "/admin/scripts/derelict-hooks"));
      return (rows ?? []).map((r) => ({ triggerId: r.trigger_id, pluginId: r.plugin_id, hook: r.hook, reason: r.reason, path: r.path ?? undefined }));
    },

    async migrateScript(id, { source, apply, allowMarkers } = {}) {
      return request<CodemodResult>("POST", `/admin/scripts/${enc(id)}/codemod`, {
        ...(source !== undefined ? { source } : {}),
        ...(apply ? { apply: true } : {}),
        ...(allowMarkers ? { allow_markers: true } : {}),
      });
    },
  };
}

/** Space identity actions where this deployment doesn't offer them (no `spaceIdentity` capability). */
export function spaceIdentityUnavailable(): SpaceIdentityActions {
  const refuse = async (): Promise<never> => {
    throw new AdminApiError("unavailable", SPACE_IDENTITY_UNAVAILABLE);
  };
  return {
    addRotationKey: refuse,
    previewOperation: refuse,
    submitOperation: refuse,
    exportRotationKey: refuse,
    startHandoff: refuse,
    cancelHandoff: refuse,
    undelegate: refuse,
    cancelMove: refuse,
    finishMove: refuse,
    abandonMove: refuse,
    releaseMove: refuse,
    setHandoffSetting: refuse,
    reauthSignIn: refuse,
  };
}

/** The identity steps, before the instance takes them from this dashboard: each says so. */
function notYet(): IdentitySetup {
  const refuse = async (): Promise<never> => {
    throw new AdminApiError("unavailable", "Change the identity mode in HappyView's own setup for now.");
  };
  return {
    status: refuse,
    changeMode: refuse,
    registerPlc: refuse,
    rotationKey: refuse,
    didDocument: refuse,
    publishedDidDocument: refuse,
    checkDidWebHost: refuse,
    attachSignIn: refuse,
    attachConfirm: refuse,
    requestPlcToken: refuse,
    submitPlcToken: refuse,
    checkPlc: refuse,
    complete: refuse,
  };
}

type WireSeries = { step: "1h" | "1d"; from: string; to: string; points: Record<string, unknown>[]; retention_days?: number };

/**
 * A counter read (GET /admin/metrics/xrpc or /delivered) as a Series, or null
 * where the release has no such route: an older instance shows the rest of
 * Analytics and simply leaves the chart out.
 */
async function readSeries(
  request: <T>(method: string, path: string) => Promise<T>,
  path: string,
  query: SeriesQuery,
  byKey: "methods" | "origins",
  totalKey: "requests" | "records",
): Promise<Series | null> {
  const params = new URLSearchParams({ from: query.from, step: query.step });
  if (query.to) params.set("to", query.to);
  let wire: WireSeries;
  try {
    wire = await request<WireSeries>("GET", `${path}?${params}`);
  } catch (cause) {
    if (cause instanceof AdminApiError && cause.status === 404) return null;
    throw cause;
  }
  return {
    step: wire.step,
    from: wire.from,
    to: wire.to,
    retentionDays: typeof wire.retention_days === "number" ? wire.retention_days : undefined,
    points: (wire.points ?? []).map((p) => ({
      start: String(p.start),
      total: Number(p[totalKey] ?? 0),
      by: Object.fromEntries(Object.entries((p[byKey] ?? {}) as Record<string, unknown>).map(([k, v]) => [k, Number(v)])),
    })),
  };
}
