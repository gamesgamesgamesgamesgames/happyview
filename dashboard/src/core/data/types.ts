/**
 * The shapes HappyUI's screens read. They are the screens' view of a
 * HappyView instance, not the wire format: an adapter (fixtures.ts,
 * happyview.ts) builds them from whatever it talks to, so a screen never
 * learns which endpoints one view took.
 *
 * Core code: nothing here may know about HappyProto.
 */

export type LexiconType = "record" | "query" | "procedure" | "subscription" | "space" | "definitions";

/**
 * Where a lexicon comes from. `project`: a file in the instance's deployed
 * project. `manual`: uploaded through the admin API or dashboard. `network`:
 * fetched from the network and followed, never edited here. `plugin`:
 * installed with a plugin, whose document only the plugin changes.
 */
export type LexiconSource = "project" | "manual" | "network" | "plugin";

/** The account that controls a lexicon's namespace, through its `_lexicon` DNS record. */
export type Authority = {
  /** The NSID's authority as a domain, for example `gamesgamesgamesgames.games`. */
  domain: string;
  /** The DID `_lexicon.<domain>` names, or null when there is no record or it was not checked. */
  did: string | null;
  handle?: string;
};

export type PublishStatus =
  | "no_rule"
  | "target_unavailable"
  | "unpublished"
  | "withdrawn"
  | "moved"
  | "outdated"
  | "current";

export type Publication = {
  status: PublishStatus;
  /** When the record now in the repo was written, if one is. */
  publishedAt?: string;
  /** The repo it goes to. */
  destination?: { did: string; handle?: string };
  /** The rule that matched, as its pattern, for example `games.gamesgamesgamesgames.*`. */
  rulePattern?: string;
  /** Whether the matching rule publishes without a click. Rule-wide, not per lexicon. */
  autoPublish: boolean;
  /** The account the record now in a repo was written to, when that isn't the destination any more. */
  publishedTo?: string;
  /** Why the destination can't be published to. */
  unavailableReason?: string;
  /** Whether the record in the repo can be removed from here. */
  canUnpublish?: boolean;
  /** The last attempt failed: why, and when. */
  lastError?: { message: string; at?: string };
};

/** Every trigger a script can answer for one lexicon. */
export type HandlerTrigger =
  | "record.index"
  | "record.create"
  | "record.update"
  | "record.delete"
  | "labeler.apply"
  | "xrpc.query"
  | "xrpc.procedure";

/** A trigger on an indexed repo's identity, account, or sync events. The id is the whole trigger. */
export type RepoEventTrigger =
  | "identity:update"
  | "account:update"
  | "account:activate"
  | "account:deactivate"
  | "account:suspend"
  | "account:delete"
  | "repo:sync";

/** Every trigger a script can answer: a lexicon's, a repo event, a job type, or a plugin's hook. */
export type ScriptTrigger = HandlerTrigger | RepoEventTrigger | "job.run" | "hook";

export type HandlerSlot = {
  trigger: HandlerTrigger;
  /** The full script id, `<trigger>:<nsid>`. */
  scriptId: string;
  /** Present when a script is set for this slot. */
  script?: ScriptSummary;
};

export type LexiconSummary = {
  nsid: string;
  type: LexiconType;
  source: LexiconSource;
  description?: string;
  authority: Authority;
  /** Records indexed under this collection. Record lexicons only. */
  recordCount?: number;
  /** Handlers set, out of the slots this type has. */
  handlers: { set: number; total: number };
  publication?: Publication;
  createdAt?: string;
  updatedAt?: string;
  /** Project lexicons only: the file that defines it. */
  path?: string;
  revision?: number;
  /**
   * A project resource the dashboard can't change: a file on the instance's
   * own disk defines it (HAP-548). Releases before HAP-548 don't say; every
   * project resource reads as locked there.
   */
  locked?: boolean;
  /** The instance's boot file (happyview.toml) declares it, so it can't be deleted here. */
  declared?: boolean;
  /** Changed in the dashboard since the last `hpy` deploy: when, and by whom (a DID). */
  editedSinceDeploy?: { at: string; by: string } | null;
  /** The plugin that installed it, while it owns it, and when the plugin stopped shipping it. */
  plugin?: { id: string; droppedAt?: string };
  /** Record lexicons: whether a backfill takes its records. */
  backfill?: boolean;
  /** Network lexicons: when its schema was last fetched, and the DID it was fetched from. */
  lastFetchedAt?: string;
  authorityDid?: string;
  /** Project lexicons: a stored copy sits under the file and answers again if the file goes. */
  shadowsStored?: boolean;
};

/** Whether the dashboard may change a lexicon or script: anything but a locked project resource. */
export const isLocked = (r: { source: string; locked?: boolean }) => r.source === "project" && r.locked !== false;

export type LexiconDetail = LexiconSummary & {
  /** The raw lexicon document. */
  json: unknown;
  handlerSlots: HandlerSlot[];
  settings: LexiconSettings;
  /** DNS resolution for the authority: the record to create, and whether it matches. */
  resolution?: Resolution;
};

export type Resolution = {
  /** `_lexicon.<authority>` */
  name: string;
  /** The value the TXT record should hold, `did=<did>`. */
  expected: string | null;
  /** What the record holds now, or null when there is none. */
  found: string | null;
  /** The lookup itself failed, such as a timeout. */
  error?: string;
  /** How many of this instance's lexicons the one record covers. */
  covers?: number;
};

export type LexiconSettings = {
  /** Record lexicons: ingest the collection from the network. */
  indexed?: boolean;
  /** Queries and procedures: what a call costs a rate-limited client, or null for the instance default. */
  tokenCost?: number | null;
  /** Queries and procedures: whether calls are rate limited at all. On unless turned off. */
  rateLimited?: boolean;
  /** The instance default token cost, shown as the field's helper. */
  defaultTokenCost: number;
  /** Rule-wide: publish matching lexicons without a click. Null when no rule matches. */
  autoPublish: boolean | null;
};

export type LexiconSettingsPatch = Partial<Pick<LexiconSettings, "indexed" | "tokenCost" | "autoPublish" | "rateLimited">>;

/** `all`: routes every XRPC the instance serves. `specific`: only the lexicons bound to it. */
export type ServiceAccess = "all" | "specific" | "unknown";

export type ServiceEntry = {
  id: string;
  /** The DID document fragment, for example `#atproto_space_host`. */
  fragment: string;
  type: string;
  access: ServiceAccess;
};

export type IndexedRecord = {
  uri: string;
  did: string;
  handle?: string;
  collection: string;
  rkey: string;
  cid: string;
  /** The record's own `createdAt`, when it carries one. Client-supplied, so not trusted for order. */
  createdAt?: string;
  /** Null where the instance didn't record it. */
  indexedAt: string | null;
  value: unknown;
  labels: RecordLabel[];
};

/** A label on a record: its value, and the DID that applied it (the record's own owner for a self-label). */
export type RecordLabel = { value: string; source: string | null };

export type RecordPage = {
  records: IndexedRecord[];
  /** Absent on the last page. */
  cursor?: string;
  /** The instance ignored the filters (a release before them): these are the matches on one unfiltered page. */
  unfiltered?: boolean;
};

/** Whether a collection's records can be deleted here, and how many there are (null when the count gave up). */
export type RecordDeletion = { count: number | null; deletable: boolean; reason: string | null };

export type RecordQuery = {
  cursor?: string;
  limit?: number;
  /** A DID, handle or AT URI. Only sent when the adapter says it can search. */
  search?: string;
  /** HAP-623 (happyview#611): one account's records. */
  did?: string;
  /** Indexed at or after this instant (RFC 3339). */
  after?: string;
  /** Indexed before this instant (RFC 3339). */
  before?: string;
  /** Records whose value at this path (`title`, `subject.uri`) equals `value`. Both or neither. */
  field?: string;
  value?: string;
  /** Newest first (the default) or oldest first. */
  dir?: "asc" | "desc";
};

/** Whether a record query asks for anything beyond a page. */
export const filtersRecords = (q: RecordQuery): boolean => Boolean(q.did || q.after || q.before || (q.field && q.value !== undefined) || q.dir === "asc");

/**
 * Whether a record passes a query's filters, as HappyView decides it: the
 * value compares by its JSON type (a number numerically, true/false as a
 * boolean, a quoted value or anything else as a string).
 */
export function recordMatches(record: Pick<IndexedRecord, "did" | "indexedAt" | "value">, q: RecordQuery): boolean {
  if (q.did && record.did !== q.did) return false;
  const at = record.indexedAt ? Date.parse(record.indexedAt) : NaN;
  if (q.after && !(at >= Date.parse(q.after))) return false;
  if (q.before && !(at < Date.parse(q.before))) return false;
  if (q.field && q.value !== undefined) {
    let got: unknown = record.value;
    for (const part of q.field.split(".")) got = got && typeof got === "object" ? (got as Record<string, unknown>)[part] : undefined;
    let want: unknown = q.value;
    try {
      const parsed: unknown = JSON.parse(q.value);
      if (typeof parsed === "number" || typeof parsed === "boolean" || typeof parsed === "string") want = parsed;
    } catch {
      // Not JSON: a plain string.
    }
    if (got !== want) return false;
  }
  return true;
}

/** Script run numbers over a stated window. */
export type ScriptStats = {
  window: "1h" | "24h" | "7d" | "30d";
  runs: number;
  /** Mean wall time per run, in milliseconds. Null when nothing ran. */
  meanMs: number | null;
  /** Peak memory over the window, in bytes. Null when nothing ran. */
  peakMemoryBytes: number | null;
  /** Runs that did not end `ok`. */
  failures: number;
};

export type ScriptSummary = {
  /** The trigger string, `<trigger>:<nsid>`. */
  id: string;
  trigger: string;
  nsid: string;
  /** The language its interpreter claims, from `script_type`. */
  language: string;
  description?: string;
  source: "project" | "manual";
  path?: string;
  updatedAt?: string;
  /** False when no installed interpreter runs `language`. */
  runnable: boolean;
  /** As on a lexicon (HAP-548): a project file on the instance's disk defines it. */
  locked?: boolean;
  editedSinceDeploy?: { at: string; by: string } | null;
  stats?: ScriptStats;
  /** Removed v2 globals the body still reads; `["unparseable"]` when it isn't Lua at all. Empty once on the v3 contract. */
  needsMigration?: string[];
  /** A compiled module's handler answers this trigger: it has no body and changes when the module is rebuilt. */
  module?: ScriptModule | null;
  /** False when its id breaks today's NSID rules: it still runs, but once deleted it can't be made again. */
  recreatable?: boolean;
  /** A script saved here sits under this project file, and runs again if the file goes. */
  shadowsStored?: boolean;
};

/** A compiled module's handler: its `[modules.<name>]` key, its crate's path, its Rust function, and the build's sha256. */
export type ScriptModule = { module: string; path: string; handler: string; hash: string };

export type ScriptDetail = ScriptSummary & { body: string };

/** A script on a plugin hook that never runs: the plugin isn't installed, or doesn't declare the hook. */
export type DerelictHook = { triggerId: string; pluginId: string; hook: string; reason: "plugin_not_installed" | "hook_not_declared" | (string & {}); path?: string };

/** The v3 codemod's rewrite: the new source, what it left marked `-- codemod:` (lines in the original), and whether it differs. */
export type CodemodResult = { source: string; notes: { line: number; message: string }[]; changed: boolean };

export type ValidationIssue = {
  /** Dotted path into the document; empty for the document as a whole. */
  path: string;
  message: string;
  severity: "error" | "warning";
};

/** `backfillJobId`: the backfill a new record lexicon started, if it did. */
export type SaveResult = { nsid: string; revision: number; issues: ValidationIssue[]; backfillJobId?: string | null };

export type PublishResult = { ok: true; publishedAt: string } | { ok: false; error: string };

/** A background job (GET /admin/jobs). */
export type JobStatus = "pending" | "running" | "pausing" | "paused" | "cancelling" | "cancelled" | "completed" | "failed";

/**
 * A job's progress as numbers to chart (HappyView's `progress_summary`,
 * happyview#615), or derived from a backfill's own record.
 */
export type JobProgress = {
  processed: number | null;
  total: number | null;
  unit: string;
  stage: string | null;
  recordsSeen: number | null;
  /** Records that changed what was stored; null when it can't be told. */
  recordsWritten: number | null;
  ratePerS: number | null;
  etaS: number | null;
  /** The total is the source's estimate (hv#620): `processed` can end above or below it. */
  totalIsEstimate?: boolean;
};

/** A line a job's script logged (GET /admin/jobs/{id}/logs), oldest first. */
export type JobLog = { id: string; level: "debug" | "info" | "warn" | "error" | (string & {}); message: string; at: string };
export type JobLogPage = { logs: JobLog[]; cursor: string | null };

export type Job = {
  id: string;
  type: string;
  status: JobStatus | string;
  input: unknown;
  progress: unknown;
  /** The chartable part of `progress`, when the job reports one. */
  summary?: JobProgress | null;
  result: unknown;
  error: string | null;
  createdBy: string;
  attempt: number;
  createdAt: string;
  startedAt: string | null;
  completedAt: string | null;
  /** Failed runs retried under its retry policy, and how many it allows. */
  retries?: number;
  maxRetries?: number;
  /** Not run before this time: a delayed run, or a retry waiting out its backoff. */
  notBefore?: string | null;
  /** The schedule that queued it. */
  scheduleId?: string | null;
  /** A backfill's own record, from HappyView's backfill routes. */
  backfill?: BackfillInfo;
};

/** A backfill as HappyView's backfill routes keep it (GET /admin/backfill/status). */
export type BackfillInfo = {
  collection: string | null;
  did: string | null;
  /** `network` for every account, `dids` for the accounts it was given. */
  scope: string;
  /** auto, replay, crawl, or the executor that runs it, such as `store-pass`. */
  source: string;
  stage: string;
  totalRepos: number | null;
  resolvedRepos: number | null;
  processedRepos: number | null;
  totalRecords: number | null;
  /** False while a crawl is still listing repos from the relay. */
  discoveryComplete: boolean;
  /** Collections whose relay listing stopped short, and the cursor it stopped at. */
  discoveryUnfinished: { collection: string; relayCursor: string | null }[];
  /** A bounded job lists only this many of its latest fetched repos; null lists every one. */
  recentCompletionsLimit: number | null;
  note: string | null;
  replay: ReplayProgress | null;
  /** Its record scripts while it runs, or what was kept when it ended. */
  hooks: HookStats | null;
  /** 429 answers from data servers, each waited out and sent again. */
  rateLimited: number;
};

export type ReplayProgress = { afterSeq: number; throughSeq: number | null; tipSeq: number | null; bytes: number; blocksFailed: number };

export type HookStats = {
  done: number;
  failed: number;
  timeouts: number;
  deadLettered: number;
  ratePerS: number;
  avgRatePerS: number;
  etaS: number | null;
  /** Script time over record time, 0 to 1. */
  scriptShare: number | null;
};

/** A recurring job schedule (GET /admin/job-schedules). */
export type JobSchedule = {
  id: string;
  jobType: string;
  cron: string | null;
  intervalSecs: number | null;
  input: unknown;
  enabled: boolean;
  /** What happens to runs that came due while nothing ran. */
  missed: "run_once" | "skip";
  maxRetries: number;
  backoffMs: number | null;
  nextRunAt: string;
  lastJobId: string | null;
  lastRunAt: string | null;
  createdBy: string;
  createdAt: string;
  /** `admin` schedules are the API's to change; happyview.toml and warm caches own the others. */
  source: "admin" | "project" | "cache";
};

export type JobPage = {
  jobs: Job[];
  cursor?: string;
  /** The instance put its backfills among the jobs (happyview#613): no separate list is needed. */
  backfillsMerged?: boolean;
};
export type JobQuery = {
  status?: string;
  cursor?: string;
  limit?: number;
  /** HAP-623 (happyview#613): one job type, `happyview.backfill` for backfills. */
  type?: string;
  /** Text in the id, the type, the error, or a backfill's collection. */
  q?: string;
  /** Newest first (the default) or oldest first. */
  dir?: "asc" | "desc";
  /** List backfills among the jobs (needs backfill:read). */
  includeBackfills?: boolean;
};

/** Whether a job passes a query's type and text, as HappyView decides them: text in its id, type, error, or a backfill's collection. */
export function jobMatches(job: Pick<Job, "id" | "type" | "error" | "status" | "backfill">, q: JobQuery): boolean {
  if (q.status && job.status !== q.status) return false;
  if (q.type && job.type !== q.type) return false;
  const text = q.q?.trim().toLowerCase();
  if (text && ![job.id, job.type, job.error ?? "", job.backfill?.collection ?? ""].some((v) => v.toLowerCase().includes(text))) return false;
  return true;
}

/** An event log entry (GET /admin/events). */
export type EventSeverity = "info" | "warn" | "error";

export type LogEvent = {
  id: string;
  type: string;
  severity: EventSeverity | string;
  actorDid: string | null;
  subject: string | null;
  detail: unknown;
  createdAt: string;
};

export type EventPage = { events: LogEvent[]; cursor?: string };

/** The entries a purge deletes: those whose subject contains this DID or AT URI. */
/** What POST /admin/events/purge deletes: entries matching every field set, or every entry. Same shapes as EventQuery's; `eventType` matches exactly. */
export type EventPurgeFilter = { eventType?: string; severity?: string; category?: string; subject?: string; after?: string; before?: string };

/** GET /admin/events filters. `severity` and `category` take comma lists; `subject` matches as a substring (case-insensitive on SQLite, case-sensitive on Postgres); `after` is inclusive, `before` exclusive (RFC 3339). */
export type EventQuery = { severity?: string; category?: string; subject?: string; after?: string; before?: string; cursor?: string; limit?: number };

/** A third-party app registered to call this instance's XRPC endpoints (GET /admin/api-clients). */
export type ApiClient = {
  id: string;
  key: string;
  name: string;
  clientUri: string;
  clientIdUrl: string;
  scopes: string;
  /** Token bucket capacity and refill per second; null uses the instance default. */
  rateLimitCapacity: number | null;
  rateLimitRefill: number | null;
  /** False: no rate limit at all (happyview#582). Undefined on releases without the switch. */
  rateLimitEnabled?: boolean;
  /** Where the client may redirect after sign-in, when the listing says. */
  redirectUris?: string[];
  /** Confidential (has a server) or public, when the listing says. */
  type?: "confidential" | "public";
  active: boolean;
  createdAt: string;
  /** HappyView's own built-in client (hpy). It can't be changed. */
  builtin: boolean;
  /**
   * Someone else's app: its users consent (the polyfill permission set)
   * before it reaches the spaces HappyView holds for them. False is the
   * operator's own app. Undefined on releases without it (happyview#547).
   */
  spaceConsent?: boolean;
  /** Where a public client's browser requests may come from; empty allows any. Undefined where the listing doesn't say. */
  allowedOrigins?: string[];
  /** The account the client was registered for, when it isn't the instance's own. */
  ownerDid?: string | null;
  /** The client this one was registered under. */
  parentClientId?: string | null;
};

/** One of a confidential client's secrets. Its value is shown once, when it's added, and never listed. */
export type ClientSecret = { id: string; label: string; createdAt: string; lastUsedAt: string | null; revokedAt: string | null };

/** A secret just added, with the only copy of its value. */
export type AddedClientSecret = { secret: ClientSecret; value: string };

/** Whether a client still has secrets that work, after one is revoked. */
export type RevokedClientSecret = { alreadyRevoked: boolean; activeSecrets: number };

/** Where a signing key is in its life: published ahead, signing, kept for its sessions, or gone. */
export type SigningKeyStatus = "pending" | "current" | "retiring" | "revoked";

/** How a new signing key takes over: once servers have seen it (about 75 minutes), or at once. */
export type KeyTakeover = "staged" | "immediate";

/** A new signing key, and the sessions from before key pinning that no rotation can end. */
export type KeyRotation = { kid: string; status: "pending" | "current"; activatesAt: string | null; orphanedSessions: number };

/** An API client's signing keys (GET /admin/api-clients/{id}/auth-keys) and the jwks_uri its metadata must publish. */
export type ClientSigningKeys = { keys: OAuthKey[]; jwksUri: string };

/** What the app's published metadata makes it, as HappyView last read it. `reason` is HappyView's own words. */
export type ConfidentialityCheck = { confidential: boolean; reason: string; checkedAt: string };

/**
 * A script variable: its key only; values are encrypted and never returned.
 * `unreadable`: the instance's key can't decrypt the value, so scripts get
 * nothing until it is set again.
 */
export type ScriptVariable = { key: string; updatedAt?: string; unreadable: boolean };

/**
 * An event a script failed on every retry (GET /admin/dead-letters). A
 * record's names its lexicon, record, and action; a label's has action
 * "label"; an identity, account, or sync event's has no lexicon, and its
 * action is the event's trigger.
 */
export type DeadLetter = {
  id: string;
  lexicon: string | null;
  uri: string | null;
  did: string | null;
  collection: string | null;
  action: string;
  error: string;
  attempts: number;
  createdAt: string;
  resolvedAt?: string;
  /** The plugin whose record script failed. */
  pluginId: string | null;
};
export type DeadLetterDetail = DeadLetter & { record: unknown };
export type DeadLetterPage = { deadLetters: DeadLetter[]; cursor?: string };
export type DeadLetterStatus = "unresolved" | "resolved" | "all";
export type DeadLetterQuery = { status?: DeadLetterStatus; collection?: string; cursor?: string; limit?: number };
/** The dead letters a bulk action covers: these, or every unresolved one, in one collection if given. */
export type DeadLetterTarget = { ids: string[] } | { all: true; collection?: string };
/** A bulk action's outcome. A dismiss of every one doesn't say how many. */
export type BulkOutcome = { succeeded: number | null; failed: number; firstError: string | null };

/** One script's runs over a window (GET /admin/metrics/scripts). */
export type ScriptMetric = {
  trigger: string;
  kind: string;
  layer: string;
  runs: number;
  failures: number;
  p50Ms: number | null;
  p95Ms: number | null;
  maxMs: number | null;
  peakMemoryBytes: number | null;
  /** Runs by how they ended: `ok`, `timeout`, and each kind of error. */
  outcomes: Record<string, number>;
  /** Mean time in the script's own code, and in the host calls it made. */
  guestMeanMs: number | null;
  hostMeanMs: number | null;
};
export type MetricsWindow = "1h" | "24h" | "7d" | "30d";
export type MetricsStep = "1m" | "30m" | "1h" | "1d";

/** One script's runs over a window (GET /admin/metrics/scripts/{trigger}), with a point per step. */
export type ScriptSeries = {
  trigger: string;
  kind: string;
  layers: string[];
  step: MetricsStep;
  /** How long stored windows (7d, 30d) are kept; 0 for forever. */
  retentionDays?: number;
  runs: number;
  outcomes: Record<string, number>;
  wallMs: { p50: number | null; p95: number | null; max: number | null; mean: number | null };
  /** Mean time in each stage of a run; null where it wasn't measured. */
  stages: { prepare: number | null; link: number | null; allocate: number | null; guest: number | null; host: number | null; settle: number | null; teardown: number | null };
  hostImports: { name: string; calls: number; meanMs: number }[];
  memoryPeak: { max: number | null; mean: number | null };
  /** Compiled modules only; null when the interpreter doesn't count them. */
  instructionsMean: number | null;
  points: { start: string; runs: number; outcomes: Record<string, number>; p50Ms: number | null; p95Ms: number | null; maxMs: number | null }[];
};

/** An admin API key (GET /admin/api-keys): the signed-in admin's own. */
export type AdminApiKey = {
  id: string;
  name: string;
  prefix: string;
  permissions: string[];
  createdAt: string;
  lastUsedAt: string | null;
  revokedAt: string | null;
};

/** Which unknown XRPC methods the instance forwards (GET /admin/settings/xrpc-proxy). */
export type XrpcProxy = {
  mode: "disabled" | "open" | "allowlist" | "blocklist" | (string & {});
  nsids: string[];
  /** Where a proxied call goes: the NSID's authority, or the caller's own PDS. */
  routing: "authority" | "serviceproxy" | (string & {});
};

/** An admin of the instance (GET /admin/users). */
export type TeamMember = { id: string; did: string; handle?: string; isSuper: boolean; permissions: string[]; createdAt: string; lastUsedAt: string | null };

/** Who a request authenticates as, and what it may do (GET /admin/me). */
export type Caller = { did: string; isSuper: boolean; permissions: string[] };

/** A labeler the instance subscribes to (GET /admin/labelers). */
export type Labeler = {
  did: string;
  handle?: string;
  status: string;
  createdAt: string;
  updatedAt: string;
  /** Its position in the labeler's stream; null before the first label. */
  cursor?: string | number | null;
  /** Declared in happyview.toml: removed from the file, not here. */
  declared?: boolean;
};

/** An installed plugin (GET /admin/plugins). */
export type Plugin = {
  id: string;
  name: string;
  version: string;
  type: string;
  enabled: boolean;
  secretsConfigured: boolean;
  requiredSecrets: number;
  updateAvailable: boolean;
  latestVersion: string | null;
  highRiskCapabilities: string[];
};

/** A publishing rule (GET /admin/lexicon-publishing). */
export type PublishingRule = {
  id: string;
  pattern: string;
  autoPublish: boolean;
  target: { kind: string; did: string | null; handle: string | null; available: boolean; reason: string | null };
  lexicons: number;
  /** The linked repo it publishes to; null for the instance account (or a removed repo). */
  linkedRepoId?: string | null;
};

/** An account lexicons can be published to (GET /admin/lexicon-publishing `targets`). */
export type PublishTarget = {
  kind: "instance" | "linked_repo" | (string & {});
  linkedRepoId: string | null;
  did: string | null;
  handle: string | null;
  available: boolean;
  reason: string | null;
  /** Whether its grant can delete a published record. */
  canUnpublish: boolean;
};

/** A lexicon record still in a repo after its lexicon was deleted. */
export type OrphanedPublication = { nsid: string; did: string };

export type RuleInput = { targetKind: "instance" | "linked_repo"; linkedRepoId?: string | null; autoPublish?: boolean };

/** Who a space lets read or write: anyone, its members, or what a managing app decides. */
export type SpaceRule = { kind: "public" } | { kind: "members" } | { kind: "app"; app: string } | { kind: "other"; type: string };
/** Which apps a space lets in: any, or the OAuth clients on its allow list. */
export type SpaceAppAccess = { kind: "open" } | { kind: "allow-list"; allowed: string[] } | { kind: "other"; type: string };

/** A space on the instance (GET /admin/spaces). */
export type Space = {
  id: string;
  uri: string;
  did: string;
  authorityDid: string;
  type: string;
  key: string;
  name: string | null;
  description: string | null;
  creatorDid: string;
  readPolicy: SpaceRule;
  writePolicy: SpaceRule;
  appAccess: SpaceAppAccess;
  createdAt: string;
  updatedAt: string;
};
export type SpacePage = {
  spaces: Space[];
  cursor?: string;
  /** Why the instance doesn't list its spaces (spaces or their inspector turned off), in its words. */
  unavailable?: string;
};
/** A space's members and record counts (GET /admin/spaces/{id}). */
export type SpaceDetail = { space: Space; members: { did: string; read: boolean; write: boolean }[]; collections: { collection: string; count: number }[] };

/** Whether moderators can read space contents here, and for how long a grant lasts (GET /admin/spaces/inspector). */
export type InspectorStatus = { enabled: boolean; defaultMinutes: number; maxMinutes: number };
export type GrantScope = "space" | "account";
/** A moderator's time-limited access to one space's contents, or to one account's in every space. */
export type AccessGrant = { id: string; userDid: string; scope: GrantScope; target: string; reason: string; createdAt: string; expiresAt: string };
/** A record in a space, read under a grant. */
export type SpaceRecord = { uri: string; did: string; collection: string; rkey: string; cid: string; indexedAt: string; value: unknown };
/** One account's record, with the space it's in. */
export type AccountSpaceRecord = SpaceRecord & { spaceId: string; spaceUri: string };
export type SpaceRecordPage<R extends SpaceRecord = SpaceRecord> = { records: R[]; cursor?: string };
/** A space an account is a member of or wrote in, with how many records it has there. */
export type AccountSpace = { space: Space; recordCount: number };
/** A space whose rules predate policies and match none, so it needs converting. */
export type RetiredSpace = { id: string; uri: string; type: string; key: string; creatorDid: string; readPolicy: SpaceRule; writePolicy: SpaceRule; allowedApps: string[] | null };
/** `spaces` is null while the inspector is off: the instance then gives only the count. */
export type RetiredSpaces = { count: number; spaces: RetiredSpace[] | null };
export type SpaceConversion = "memberspace" | "managedspace";

/** Who holds one of a space DID's rotation keys, as far as the instance knows. */
export type RotationKeyHolder = "happyview" | "creator" | "other";

/** A PLC operation the instance signed for a space's DID. `summary` is a {@link SpaceIdentityChange}. */
export type SpaceIdentityOperation = { id: string; prev: string; summary: SpaceIdentityChange; state: string; actorDid: string; createdAt: string };

/** A space DID as the PLC directory has it, and what the instance signed for it (GET /admin/spaces/{id}/identity). */
export type SpaceIdentity = {
  did: string;
  /** Highest authority first. */
  rotationKeys: { key: string; holder: RotationKeyHolder }[];
  verificationMethods: Record<string, string>;
  services: Record<string, { type: string; endpoint: string }>;
  alsoKnownAs: string[];
  headCid: string;
  headCreatedAt: string;
  /** The instance's rotation key is still listed, so it can sign. */
  happyviewCanSign: boolean;
  operations: SpaceIdentityOperation[];
};

/** The parts of a space DID's document an operation replaces; a part left out stays as it is. */
export type SpaceIdentityChanges = {
  rotationKeys?: string[];
  verificationMethods?: Record<string, string>;
  services?: Record<string, { type: string; endpoint: string }>;
  alsoKnownAs?: string[];
};

/** What an operation changes, before or after it's signed. */
export type SpaceIdentityChange = {
  rotationKeysAdded: string[];
  rotationKeysRemoved: string[];
  rotationKeysReordered: boolean;
  verificationMethodsChanged: string[];
  servicesChanged: string[];
  alsoKnownAsChanged: boolean;
  /** The operation drops the instance's own rotation key: it can sign nothing more for the DID. */
  relinquishes: boolean;
  /** What it takes from the instance's hosting of the space, which need acknowledging. */
  warnings: string[];
};

/** The instance's rotation key for a space DID, shown once. */
export type ExportedRotationKey = { did: string; keyType: string; publicKey: string; privateKeyMultibase: string };

/** Where a space is hosted: here, on its way to another PDS, or on another PDS. */
export type SpaceHosting = "hosted" | "handing_off" | "delegated";

/**
 * A move of a space to another PDS. `space_did` hands the space's own DID
 * to a PDS an admin names; `user_authority` moves a creator-DID space to
 * its creator's PDS, at the creator's request.
 */
export type SpaceHandoff = {
  id: string;
  kind?: "space_did" | "user_authority";
  targetPds: string;
  handle: string;
  step: string;
  state: "active" | "cancelling" | "completed" | "failed" | "cancelled" | (string & {});
  error: string | null;
  startedBy: string;
  switchedAt: string | null;
  watchUntil: string | null;
  createdAt: string;
  updatedAt: string;
  /** A creator's move: when its import was sent and landed, and when it was held over a repo already there. */
  move?: { importStartedAt: string | null; importedAt: string | null; heldAt: string | null } | null;
};

/** GET /admin/spaces/{id}/handoff: where the space is hosted, and its newest move. */
export type SpaceHandoffStatus = { hosting: SpaceHosting; handoff: SpaceHandoff | null };

/** How the instance identifies itself on the network (GET /admin/service-identity). */
export type ServiceIdentity = { mode: string; did: string | null; attachedAccountDid: string | null; setupComplete: boolean; updatedAt: string | null };
export type VerificationMethod = { id: string; fragment: string; keyType: string; publicKey: string; createdAt: string };

/** Ingest by collection and action over a window (GET /admin/metrics/ingest). */
export type IngestMetric = {
  collection: string;
  action: string;
  records: number;
  perSecond: number;
  p50Ms: number | null;
  p95Ms: number | null;
  scriptShare: number | null;
  failed: number;
  /** Records a hook ran out of time on, and records put in dead letters (GET /admin/metrics/ingest). */
  timeouts?: number;
  deadLettered?: number;
};
export type Totals = { records: number; collections: number; byCollection?: { collection: string; count: number }[] };

/** One step of a counter (GET /admin/metrics/xrpc or /delivered): its start, the total, and the total by kind. */
export type SeriesPoint = { start: string; total: number; by: Record<string, number> };

/**
 * A counter over a range: one point per step that saw any. `retentionDays`
 * is how long the instance keeps the counter (its plan's log retention), so a
 * range reaching further back is read as what exists.
 */
export type Series = { step: "1h" | "1d"; from: string; to: string; points: SeriesPoint[]; retentionDays?: number };
export type SeriesQuery = { from: string; to?: string; step: "1h" | "1d" };

export type ScriptInput = { id: string; language: string; body: string; description?: string };
/** The fields of a script an edit changes; a null description clears it. */
export type ScriptPatch = { language?: string; body?: string; description?: string | null };

/** One file of the declarations an interpreter renders for editors: LuaLS `---@meta` files, or `.d.ts` modules. */
export type DeclarationFile = { path: string; contents: string };
/**
 * How a client is rate limited (HAP-460): by the instance default, by its
 * own token bucket, or not at all. "off" needs the `rateLimitOff` capability.
 */
export type RateLimit = { mode: "default" } | { mode: "custom"; capacity: number; refill: number } | { mode: "off" };

export type ApiClientInput = {
  name: string;
  /** Public clients only; empty allows any origin. */
  allowedOrigins?: string[];
  clientIdUrl: string;
  clientUri: string;
  redirectUris: string[];
  scopes?: string;
  type: "confidential" | "public";
  /** Sent only where the release has it (`spaceConsent` capability). */
  requireSpaceConsent?: boolean;
  /** Left out, the instance's default applies. */
  rateLimit?: RateLimit;
};

/** What editing a client can change (a PUT): only the fields given. */
export type ApiClientPatch = Partial<Pick<ApiClientInput, "name" | "clientUri" | "redirectUris" | "scopes" | "rateLimit" | "allowedOrigins">>;

/** A permission an API key or user can hold (GET /admin/permissions). */
export type Permission = { key: string; name: string; description: string; category: string };

/** A preset of permissions for a new team member (GET /admin/permissions `templates`). */
export type PermissionTemplate = { key: string; label: string; permissions: string[] };

/** A key the instance signs OAuth client assertions with (GET /admin/oauth/instance-key). */
export type OAuthKey = {
  kid: string;
  status: SigningKeyStatus;
  createdAt: string;
  /** When a pending key takes over. */
  activatesAt: string | null;
  /** Live sessions pinned to it (kept after a revoke: the sessions that revoke ended). */
  sessionCount: number;
};

/** A domain the instance serves, each with its own OAuth client identity (GET /admin/domains). */
export type InstanceDomain = { id: string; url: string; primary: boolean; createdAt: string; updatedAt: string };

/** A grant to write to someone's repo (GET /admin/linked-repos). */
export type LinkedRepo = {
  id: string;
  /** Null for an open grant nobody has authorized yet. */
  did: string | null;
  handle: string | null;
  reason: string | null;
  scopes: string;
  status: "pending" | "active" | "needs_reauth" | (string & {});
  lastError: string | null;
  lastRefreshedAt: string | null;
  authorizedAt: string | null;
  createdBy: string;
  createdAt: string;
};

/** An outstanding invite: only its hash is kept, so it can be revoked but never shown again. */
export type LinkedRepoInvite = { id: string; expiresAt: string };

/** An instance setting and where its value comes from (GET /admin/settings). */
export type InstanceSetting = { key: string; value: string; source: "database" | "env" | "project" | (string & {}) };

/** Connection pools (GET /admin/settings/db-info). */
/** How XRPC callers without an API client are rate limited (GET /admin/settings/caller-budgets). Per-caller budgets need TRUSTED_PROXIES. */
export type CallerBudgets = { chosen: "per_caller" | "shared"; effective: "per_caller" | "shared"; trustedProxies: boolean };

export type DbInfo = {
  backend: string;
  serverMaxConnections: number | null;
  mainPoolSize: number;
  backfillPoolSize: number;
  restartRecommended: boolean;
};

/** `locked`: the hosting platform fixes it (happyview#608); undefined on releases that don't say. */
export type FeatureFlag = { key: string; name: string; description: string; enabled: boolean; locked?: boolean };

/** The database's size, free space, checkpoints and one-time vacuum (GET /admin/database/status). */
export type DatabaseStatus = {
  backend: "sqlite" | "postgres" | (string & {});
  disk: {
    dbBytes: number;
    walBytes: number;
    dbFree: number | null;
    tempFree: number | null;
    sameFilesystem: boolean;
    dbPath: string;
    tempPath: string;
  } | null;
  feasibility:
    | { status: "ok" }
    | { status: "insufficient"; needed: number; available: number; path: string }
    | { status: "unknown"; path: string }
    | null;
  vacuum: {
    requestedAt: string | null;
    attemptStartedAt: string | null;
    completedAt: string | null;
    lastResult: { at: string; bytesBefore: number; bytesAfter: number; reclaimed: number; error: string | null } | null;
  } | null;
  checkpoint: { at: string; busy: boolean; walFrames: number; checkpointedFrames: number } | null;
  checkpointIntervalSecs: number;
  walCheckpointBytes: number;
  /** How plugin SQL is isolated on Postgres; null on SQLite. */
  pluginSqlMode: string | null;
};

/** The live Jetstream consumer (GET /admin/jetstream/status). */
export type JetstreamStatus = {
  protocol: "v1" | "v2" | null;
  host: string | null;
  connected: boolean;
  compression: boolean;
  dictionaryId: number | null;
  appliedSeq: number | null;
  appliedTimeUs: number | null;
  lagMs: number | null;
  workerQueueDepths: number[];
  nowMs: number;
  workerBusySinceMs: (number | null)[];
};

/** What a dashboard edit changed in a deployed project (HAP-548): a file, or a key or list member in happyview.toml. */
export type ProjectEditKind = "lexicon" | "script" | "network_lexicon" | "labeler";

/** One place the dashboard changed since the last `hpy` deploy (`GET /admin/project` `drift`). */
export type ProjectEdit = {
  kind: ProjectEditKind;
  /** The NSID, script id or labeler DID. */
  id: string;
  /** Project-relative. */
  path: string;
  /** Inside happyview.toml, the key written; empty for a whole file. */
  key: string[];
  at: string;
  by: string;
  /** False when the edit removed it (a lexicon or script that's gone). */
  exists: boolean;
};

/** About the instance (public GET /config). */
export type InstanceInfo = {
  version: string | null;
  publicUrl: string | null;
  database: string | null;
  jetstreamUrl: string | null;
  relayUrl: string | null;
  plcUrl: string | null;
  /** Startup configuration problems, such as a weak SESSION_SECRET; empty when there are none. */
  configErrors: string[];
};

/** A HappyView release the update check found. */
export type HappyViewOffer = { version: string; channel: string; releaseUrl: string | null; upgradeGuideUrl: string | null; severity: "routine" | "security" };

/** What HappyView's update check knows (GET /admin/update-status). */
export type UpdateStatus = {
  state: "unknown" | "current" | "available" | "disabled" | "dev";
  current: string;
  channel: string | null;
  /** A newer version on the instance's own channel. */
  available: HappyViewOffer | null;
  /** A version on another line worth knowing about, never an upgrade offer. */
  otherLine: HappyViewOffer | null;
  checkedAt: string | null;
  lastError: string | null;
  /** A hosting platform upgrades the instance. */
  managed: boolean;
};

export type TelemetryMode = "off" | "manual" | "auto";
export type TelemetryDetail = "lexiconNames" | "lexiconStructure" | "lexiconDocuments";

/** What the instance shares with HappyView's telemetry collector (GET /admin/settings/telemetry). */
export type TelemetrySettings = {
  mode: TelemetryMode;
  contact: string | null;
  lexiconNames: boolean;
  lexiconStructure: boolean;
  lexiconDocuments: boolean;
  collectorUrl: string;
  /** Whether anyone has answered the telemetry question on this instance. */
  prompted: boolean;
  /** The hosting platform requires a daily report, so nothing here can change. */
  managed: boolean;
};

/** Whether ingest is held off (GET /admin/ingest): `invalid` when INGEST_PAUSED isn't true or false. */
export type IngestStatus = { paused: boolean; invalid: boolean };

/** A change to the telemetry settings: an omitted field stays as it is. */
export type TelemetryChange = Partial<Pick<TelemetrySettings, "mode" | TelemetryDetail>> & { contact?: string };
