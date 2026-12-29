import type { LimitReached } from "@/types/limits";
import type { LexiconChange, LexiconHolder } from "@/types/plugins";
import { LEXICON_CONFLICT, errorMessage } from "@/lib/error-message";
import { parseLimitReached } from "@/lib/limits";
import { sendsJson } from "@/lib/json-request";
import type { ApiKeySummary, CreateApiKeyResponse } from "@/types/api-keys";
import type { StatsResponse } from "@/types/stats";
import type { LexiconSummary, LexiconDetail } from "@/types/lexicons";
import type { NetworkLexiconSummary } from "@/types/network-lexicons";
import type {
  CreatePublishRuleBody,
  LexiconDnsCheck,
  LexiconDnsEntry,
  LexiconPublishingOverview,
  PublishOutcome,
  PublishRule,
  UpdatePublishRuleBody,
} from "@/types/lexicon-publishing";
import type { ResolvedIdentity } from "@/types/identity";
import type {
  BackfillCollection,
  BackfillJob,
  BackfillReposResponse,
  PdsSummaryResponse,
  BackfillErrorsResponse,
} from "@/types/backfill";
import type {
  Job,
  JobLogsResponse,
  JobSchedule,
  JobSchedulesResponse,
  JobsListResponse,
} from "@/types/jobs";
import type {
  IngestMetricsResponse,
  LiveMetricsResponse,
  MetricsStep,
  MetricsWindow,
  ScriptMetricsListResponse,
  ScriptSeriesResponse,
} from "@/types/metrics";
import type {
  CreateLinkedRepoBody,
  LinkedRepo,
  LinkedReposListResponse,
} from "@/types/linked-repos";
import type { UserSummary } from "@/types/users";
import type { AdminListRecordsResponse } from "@/types/records";
import type { BackfillSource } from "@/types/backfill";
import type {
  AdminListSpaceRecordsResponse,
  AdminListSpacesResponse,
  RetiredSpacesResponse,
  AdminSpaceDetail,
  AccessGrant,
  GrantScope,
  InspectorStatus,
  AdminAccountSpace,
  AdminAccountRecord,
} from "@/types/spaces";
import type { EventLogEntry, EventsListResponse } from "@/types/events";
import type { ScriptVariableSummary } from "@/types/script-variables";
import type {
  Script,
  ScriptLanguage,
  UpsertScriptBody,
  PatchScriptBody,
  CodemodResult,
  CodemodRequestBody,
} from "@/types/scripts";
import type { LabelerSummary } from "@/types/labelers";
import type { EditorDeclarations } from "@/types/editor";
import type {
  ApiClientSummary,
  CreateApiClientResponse,
  ApiClientAuthKey,
  ApiClientAuthProbe,
  ApiClientAuthKeysResponse,
  RevokeApiClientAuthKeyResult,
  RevokeAllApiClientAuthKeysResult,
  ApiClientSecret,
  CreatedApiClientSecret,
  RevokeApiClientSecretResult,
  KeyRotationResult,
  InstanceOauthKeysResponse,
  RevokeInstanceKeyResult,
} from "@/types/api-clients";
import type { SettingEntry } from "@/types/settings";
import type {
  ExternalProvider,
  LinkedAccount,
  AuthorizeResponse,
  UnlinkResponse,
  ConnectResponse,
  RefreshResponse,
} from "@/types/external-accounts";
import type {
  DeadLettersListResponse,
  DeadLetterDetail,
  DeadLetterCountResponse,
  BulkActionResponse,
  BulkItemsResponse,
} from "@/types/dead-letters";

export type { ApiKeySummary, CreateApiKeyResponse } from "@/types/api-keys";
export type { CollectionStat, StatsResponse } from "@/types/stats";
export type { LexiconSummary, LexiconDetail } from "@/types/lexicons";
export type { NetworkLexiconSummary } from "@/types/network-lexicons";
export type {
  BackfillJob,
  BackfillRepoEntry,
  BackfillReposResponse,
  PdsSummaryEntry,
  PdsSummaryResponse,
  BackfillEvent,
  BlueskyProfile,
} from "@/types/backfill";
export type {
  LinkedRepo,
  LinkedReposListResponse,
  CreateLinkedRepoBody,
} from "@/types/linked-repos";
export type { UserSummary } from "@/types/users";
export type { AdminRecord, AdminListRecordsResponse } from "@/types/records";
export type { EventLogEntry, EventsListResponse } from "@/types/events";
export type { ScriptVariableSummary } from "@/types/script-variables";
export type {
  Script,
  ScriptLanguage,
  TriggerKind,
  TriggerFamily,
  UpsertScriptBody,
  PatchScriptBody,
} from "@/types/scripts";
export {
  TRIGGER_KIND_LABELS,
  TRIGGER_FAMILY_LABELS,
  familyOf,
  parseTriggerId,
} from "@/types/scripts";
export { DEFAULT_SCRIPT_BODY } from "@/lib/lua-templates";
export type { LabelerSummary } from "@/types/labelers";
export type { RecordLabel } from "@/types/records";
export type {
  ApiClientSummary,
  CreateApiClientResponse,
  ApiClientAuthKey,
  ApiClientAuthProbe,
  ApiClientAuthKeysResponse,
  RevokeApiClientAuthKeyResult,
  RevokeAllApiClientAuthKeysResult,
  ApiClientSecret,
  CreatedApiClientSecret,
  RevokeApiClientSecretResult,
  KeyRotationResult,
  InstanceOauthKey,
  InstanceOauthKeysResponse,
  RevokeInstanceKeyResult,
} from "@/types/api-clients";
export type {
  SettingEntry,
  InstanceSettings,
  ScriptLimitSettings,
} from "@/types/settings";
export {
  INSTANCE_SETTING_KEYS,
  SCRIPT_LIMIT_BOUNDS,
  SCRIPT_LIMIT_DEFAULTS,
  SCRIPT_LIMIT_SETTING_KEYS,
} from "@/types/settings";
export type {
  ExternalProvider,
  LinkedAccount,
  AuthorizeResponse,
  UnlinkResponse,
  ConnectResponse,
  RefreshResponse,
  ConfigSchema,
  ConfigProperty,
} from "@/types/external-accounts";
export type {
  DeadLetterSummary,
  DeadLetterDetail,
  DeadLettersListResponse,
  DeadLetterCountResponse,
  BulkActionResponse,
  BulkItemsResponse,
} from "@/types/dead-letters";

const BASE_PATH = process.env.NEXT_PUBLIC_BASE_PATH || "";

/** A lexicon another source holds, as a `LexiconConflict` names it. */
export type HeldLexicon = {
  id: string;
  held_by: LexiconHolder | null;
  /** What the plugin's copy changes from the one held. */
  changes?: LexiconChange[];
};

/** One thing wrong with an uploaded lexicon, and where in the document. */
export type LexiconIssue = {
  /** A dotted path, e.g. `defs.main.record.properties.title`. */
  path: string;
  message: string;
  severity: "error" | "warning";
};

export class ApiError extends Error {
  status: number;
  /**
   * The removed v2 globals a refused script save named, from the response's
   * `removed_globals`. Absent on every other error.
   */
  removedGlobals?: string[];
  /**
   * Per-field problems a refused lexicon upload named, from the response's
   * `issues`. Absent on every other error.
   */
  lexiconIssues?: LexiconIssue[];
  /**
   * The limit a `LimitReached` refusal hit, with the host's wording. Absent
   * on every other error.
   */
  limitReached?: LimitReached;
  /** The XRPC error name, when the body carries one beside a message. */
  code?: string;
  /** The lexicons a `LexiconConflict` refusal names, with their holders.
   * Absent on every other error. */
  lexiconConflicts?: HeldLexicon[];
  constructor(
    status: number,
    message: string,
    removedGlobals?: string[],
    lexiconIssues?: LexiconIssue[],
    limitReached?: LimitReached,
    code?: string,
    lexiconConflicts?: HeldLexicon[],
  ) {
    super(message);
    this.status = status;
    this.removedGlobals = removedGlobals;
    this.lexiconIssues = lexiconIssues;
    this.limitReached = limitReached;
    this.code = code;
    this.lexiconConflicts = lexiconConflicts;
  }
}

async function apiFetch<T = unknown>(
  path: string,
  options?: RequestInit,
): Promise<T> {
  const headers: Record<string, string> = {};
  if (sendsJson(options)) {
    headers["Content-Type"] = "application/json";
  }

  const res = await fetch(`${BASE_PATH}${path}`, {
    ...options,
    headers: { ...headers, ...options?.headers },
    credentials: "same-origin",
  });

  if (!res.ok) {
    const text = await res.text().catch(() => res.statusText);
    let message = text;
    let removedGlobals: string[] | undefined;
    let lexiconIssues: LexiconIssue[] | undefined;
    let limitReached: LimitReached | undefined;
    let code: string | undefined;
    let lexiconConflicts: HeldLexicon[] | undefined;
    try {
      const parsed = JSON.parse(text);
      message = errorMessage(parsed) ?? message;
      if (
        typeof parsed.error === "string" &&
        typeof parsed.message === "string"
      ) {
        code = parsed.error;
      }
      if (parsed.error === LEXICON_CONFLICT && Array.isArray(parsed.lexicons)) {
        lexiconConflicts = parsed.lexicons;
      }
      // A refused project change names each file it would break.
      if (
        parsed.error === "InvalidProject" &&
        typeof parsed.message === "string"
      ) {
        const problems: { path?: string; line?: number; message?: string }[] =
          Array.isArray(parsed.problems) ? parsed.problems : [];
        message = [
          parsed.message,
          ...problems.map(
            (p) =>
              [p.path, p.line]
                .filter((x) => x !== undefined && x !== "")
                .join(":") + `: ${p.message ?? ""}`,
          ),
        ].join("\n");
      }
      if (Array.isArray(parsed.removed_globals)) {
        removedGlobals = parsed.removed_globals;
      }
      if (Array.isArray(parsed.issues)) {
        lexiconIssues = parsed.issues;
      }
      limitReached = parseLimitReached(parsed);
      if (limitReached) message = limitReached.message;
    } catch {
      /* not JSON, use raw text */
    }
    throw new ApiError(
      res.status,
      message,
      removedGlobals,
      lexiconIssues,
      limitReached,
      code,
      lexiconConflicts,
    );
  }
  if (res.status === 204) return null as T;
  const text = await res.text();
  if (!text) return null as T;
  return JSON.parse(text);
}

// Stats
export function getStats() {
  return apiFetch<StatsResponse>("/admin/stats");
}

export interface IngestStatus {
  paused: boolean;
  reason: "configured" | "invalid_value" | null;
}

export function getIngest() {
  return apiFetch<IngestStatus>("/admin/ingest");
}

export function getCollections() {
  return apiFetch<{ collections: string[] }>("/admin/records/collections");
}

// Lexicons
export function getLexicons() {
  return apiFetch<LexiconSummary[]>("/admin/lexicons");
}

export function getLexicon(id: string) {
  return apiFetch<LexiconDetail>(`/admin/lexicons/${encodeURIComponent(id)}`);
}

export function uploadLexicon(body: {
  lexicon_json: unknown;
  backfill?: boolean;
  indexed?: boolean;
  token_cost?: number | null;
  rate_limited?: boolean;
}) {
  return apiFetch<{
    id: string;
    revision: number;
    /**
     * Warnings about a lexicon that was accepted anyway — a `subscription`,
     * which stores and generates no endpoint, is the one that matters.
     * Errors never reach here; they are an `ApiError`.
     */
    issues?: LexiconIssue[];
  }>("/admin/lexicons", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function deleteLexicon(id: string, deleteRecords = false) {
  const query = deleteRecords ? "?delete_records=true" : "";
  return apiFetch(`/admin/lexicons/${encodeURIComponent(id)}${query}`, {
    method: "DELETE",
  });
}

// How many records are indexed under a record lexicon's collection. Asked
// for only when the delete confirm opens, because it is a COUNT(*).
export function getLexiconRecordCount(id: string) {
  return apiFetch<{
    collection: string;
    /** Null when the count could not be read; the delete does not need it. */
    count: number | null;
    /** False when a shared record store serves this collection. */
    deletable: boolean;
    not_deletable_reason: string | null;
  }>(`/admin/lexicons/${encodeURIComponent(id)}/record-count`);
}

// Lexicon publishing
export function getLexiconPublishing() {
  return apiFetch<LexiconPublishingOverview>("/admin/lexicon-publishing");
}

export function getLexiconPublishingDns() {
  return apiFetch<LexiconDnsEntry[]>("/admin/lexicon-publishing/dns");
}

export function checkLexiconDns(nsid: string) {
  return apiFetch<LexiconDnsCheck>(
    `/admin/lexicon-publishing/dns/${encodeURIComponent(nsid)}`,
  );
}

export function createPublishRule(body: CreatePublishRuleBody) {
  return apiFetch<PublishRule>("/admin/lexicon-publishing/rules", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function updatePublishRule(id: string, body: UpdatePublishRuleBody) {
  return apiFetch<PublishRule>(
    `/admin/lexicon-publishing/rules/${encodeURIComponent(id)}`,
    { method: "PATCH", body: JSON.stringify(body) },
  );
}

export function deletePublishRule(id: string) {
  return apiFetch(`/admin/lexicon-publishing/rules/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export function publishLexicons(nsids: string[]) {
  return apiFetch<{ results: PublishOutcome[] }>(
    "/admin/lexicon-publishing/publish",
    { method: "POST", body: JSON.stringify({ nsids }) },
  );
}

export function unpublishLexicon(nsid: string) {
  return apiFetch("/admin/lexicon-publishing/unpublish", {
    method: "POST",
    body: JSON.stringify({ nsid }),
  });
}

// Network Lexicons
export function getNetworkLexicons() {
  return apiFetch<NetworkLexiconSummary[]>("/admin/network-lexicons");
}

export function resolveNetworkLexicon(nsid: string, signal?: AbortSignal) {
  return apiFetch<{
    nsid: string;
    authority_did: string;
    type: string | null;
    lexicon_json: Record<string, unknown>;
  }>(`/admin/network-lexicons/resolve/${encodeURIComponent(nsid)}`, { signal });
}

export function addNetworkLexicon(body: {
  nsid: string;
  backfill?: boolean;
  indexed?: boolean;
}) {
  return apiFetch<{
    nsid: string;
    authority_did: string;
    revision: number;
    backfill_job_id: string | null;
    backfill_deferred: boolean;
  }>("/admin/network-lexicons", { method: "POST", body: JSON.stringify(body) });
}

export function deleteNetworkLexicon(nsid: string, deleteRecords = false) {
  const query = deleteRecords ? "?delete_records=true" : "";
  return apiFetch(
    `/admin/network-lexicons/${encodeURIComponent(nsid)}${query}`,
    { method: "DELETE" },
  );
}

// Backfill
export function getBackfillJobs() {
  return apiFetch<BackfillJob[]>("/admin/backfill/status");
}

export function getBackfillCollection(nsid: string) {
  return apiFetch<BackfillCollection>(
    `/admin/backfill/collections/${encodeURIComponent(nsid)}`,
  );
}

export function createBackfillJob(body: {
  collection?: string;
  dids?: string[];
  source?: BackfillSource;
  // Start the collection's relay listing here instead of at its first page.
  relay_cursor?: string;
}) {
  return apiFetch<{ id: string; status: string }>("/admin/backfill", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function cancelBackfillJob(id: string) {
  return apiFetch<{ id: string; status: string }>(
    `/admin/backfill/${id}/cancel`,
    { method: "POST" },
  );
}

export function pauseBackfillJob(id: string) {
  return apiFetch<{ id: string; status: string }>(
    `/admin/backfill/${id}/pause`,
    { method: "POST" },
  );
}

export function resumeBackfillJob(id: string) {
  return apiFetch<{ id: string; status: string }>(
    `/admin/backfill/${id}/resume`,
    { method: "POST" },
  );
}

export function getBackfillRepos(
  jobId: string,
  params: { phase?: string; cursor?: string; limit?: number } = {},
) {
  const search = new URLSearchParams();
  if (params.phase) search.set("phase", params.phase);
  if (params.cursor) search.set("cursor", params.cursor);
  if (params.limit) search.set("limit", String(params.limit));
  const qs = search.toString();
  return apiFetch<BackfillReposResponse>(
    `/admin/backfill/${jobId}/repos${qs ? `?${qs}` : ""}`,
  );
}

export function getBackfillPdsSummary(jobId: string) {
  return apiFetch<PdsSummaryResponse>(`/admin/backfill/${jobId}/pds-summary`);
}

export function flushBackfillDetails(jobId: string) {
  return apiFetch(`/admin/backfill/${jobId}/details`, { method: "DELETE" });
}

export function flushAllBackfillDetails() {
  return apiFetch(`/admin/backfill/details`, { method: "DELETE" });
}

export function getBackfillErrors(
  jobId: string,
  params: { kind?: string; cursor?: string; limit?: number } = {},
) {
  const search = new URLSearchParams();
  if (params.kind) search.set("kind", params.kind);
  if (params.cursor) search.set("cursor", params.cursor);
  if (params.limit) search.set("limit", String(params.limit));
  const qs = search.toString();
  return apiFetch<BackfillErrorsResponse>(
    `/admin/backfill/${jobId}/errors${qs ? `?${qs}` : ""}`,
  );
}

export function retryFailedBackfill(jobId: string, kinds?: string[]) {
  return apiFetch<{ id: string }>(`/admin/backfill/${jobId}/retry-failed`, {
    method: "POST",
    body: JSON.stringify(kinds ? { kinds } : {}),
  });
}

// Metrics
export function getScriptMetrics(window: MetricsWindow = "1h") {
  return apiFetch<ScriptMetricsListResponse>(
    `/admin/metrics/scripts?window=${window}`,
  );
}

export function getScriptSeries(
  trigger: string,
  window: MetricsWindow = "1h",
  step?: MetricsStep,
) {
  const qs = new URLSearchParams({ window });
  if (step) qs.set("step", step);
  return apiFetch<ScriptSeriesResponse>(
    `/admin/metrics/scripts/${encodeURIComponent(trigger)}?${qs}`,
  );
}

export function getIngestMetrics(window: MetricsWindow = "1h") {
  return apiFetch<IngestMetricsResponse>(
    `/admin/metrics/ingest?window=${window}`,
  );
}

export function getLiveMetrics() {
  return apiFetch<LiveMetricsResponse>("/admin/metrics/live");
}

// Jobs
export function getJobs(
  params: { status?: string; limit?: number; cursor?: string } = {},
) {
  const qs = new URLSearchParams();
  if (params.status) qs.set("status", params.status);
  if (params.limit) qs.set("limit", String(params.limit));
  if (params.cursor) qs.set("cursor", params.cursor);
  const query = qs.toString();
  return apiFetch<JobsListResponse>(`/admin/jobs${query ? `?${query}` : ""}`);
}

export function getJob(id: string) {
  return apiFetch<Job>(`/admin/jobs/${id}`);
}

export function cancelJob(id: string) {
  return apiFetch<{ status: string }>(`/admin/jobs/${id}/cancel`, {
    method: "POST",
  });
}

export function pauseJob(id: string) {
  return apiFetch<{ status: string }>(`/admin/jobs/${id}/pause`, {
    method: "POST",
  });
}

export function resumeJob(id: string) {
  return apiFetch<{ status: string }>(`/admin/jobs/${id}/resume`, {
    method: "POST",
  });
}

export function getJobSchedules() {
  return apiFetch<JobSchedulesResponse>("/admin/job-schedules");
}

export function pauseJobSchedule(id: string) {
  return apiFetch<JobSchedule>(
    `/admin/job-schedules/${encodeURIComponent(id)}/pause`,
    { method: "POST" },
  );
}

export function resumeJobSchedule(id: string) {
  return apiFetch<JobSchedule>(
    `/admin/job-schedules/${encodeURIComponent(id)}/resume`,
    { method: "POST" },
  );
}

export function deleteJobSchedule(id: string) {
  return apiFetch(`/admin/job-schedules/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export function getJobLogs(
  id: string,
  params: { limit?: number; cursor?: string } = {},
) {
  const qs = new URLSearchParams();
  if (params.limit) qs.set("limit", String(params.limit));
  if (params.cursor) qs.set("cursor", params.cursor);
  const query = qs.toString();
  return apiFetch<JobLogsResponse>(
    `/admin/jobs/${id}/logs${query ? `?${query}` : ""}`,
  );
}

// Linked Repos
export function getLinkedRepos() {
  return apiFetch<LinkedReposListResponse>("/admin/linked-repos");
}

export function createLinkedRepo(body: CreateLinkedRepoBody) {
  return apiFetch<LinkedRepo>("/admin/linked-repos", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function authorizeLinkedRepo(id: string) {
  return apiFetch<{ authorize_url: string }>(
    `/admin/linked-repos/${id}/authorize`,
    { method: "POST" },
  );
}

export function inviteLinkedRepo(id: string) {
  return apiFetch<{ invite_url: string; expires_at: string }>(
    `/admin/linked-repos/${id}/invite`,
    { method: "POST" },
  );
}

export function deleteLinkedRepo(id: string) {
  return apiFetch<{ deleted: boolean }>(`/admin/linked-repos/${id}`, {
    method: "DELETE",
  });
}

// Linked Repos — outstanding invites. `invite_id` is the stored SHA-256 of
// the token, not the token itself: the actual link is only ever returned
// once, at mint time, so this list is metadata-only by design.
export interface LinkedRepoInvite {
  invite_id: string;
  expires_at: string;
}

export interface LinkedRepoInvitesResponse {
  invites: LinkedRepoInvite[];
}

export function getLinkedRepoInvites(id: string) {
  return apiFetch<LinkedRepoInvitesResponse>(
    `/admin/linked-repos/${id}/invites`,
  );
}

export function revokeLinkedRepoInvite(id: string, inviteId: string) {
  return apiFetch<{ revoked: boolean }>(
    `/admin/linked-repos/${id}/invites/${encodeURIComponent(inviteId)}`,
    { method: "DELETE" },
  );
}

// Linked Repos — public invite landing page (unauthenticated, token-gated)
export interface LinkedRepoInviteInfo {
  valid: boolean;
  app_name: string;
  logo_url: string | null;
  scopes: string[];
  reason: string | null;
  pinned_identifier: string | null;
  expires_at: string | null;
}

export function getLinkedRepoInvite(token: string) {
  return apiFetch<LinkedRepoInviteInfo>(
    `/auth/linked-repo/info?token=${encodeURIComponent(token)}`,
  );
}

// Users
export function getUsers() {
  return apiFetch<UserSummary[]>("/admin/users");
}

export function getUser(id: string) {
  return apiFetch<UserSummary>(`/admin/users/${encodeURIComponent(id)}`);
}

export function addUser(body: {
  did: string;
  template?: string;
  permissions?: string[];
}) {
  return apiFetch<{ id: string; did: string }>("/admin/users", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function resolveIdentity(
  identifier: string,
  options: { profile?: boolean } = {},
) {
  const params = new URLSearchParams({ identifier });
  if (options.profile) params.set("profile", "true");
  const qs = params.toString();
  return apiFetch<ResolvedIdentity>(`/admin/identity/resolve?${qs}`);
}

export function deleteUser(id: string) {
  return apiFetch(`/admin/users/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export function updateUserPermissions(
  id: string,
  body: { grant?: string[]; revoke?: string[] },
) {
  return apiFetch(`/admin/users/${encodeURIComponent(id)}/permissions`, {
    method: "PATCH",
    body: JSON.stringify(body),
  });
}

export function transferSuper(body: { target_user_id: string }) {
  return apiFetch("/admin/users/transfer-super", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

// Permissions catalog
export type PermissionEntry = {
  key: string;
  name: string;
  description: string;
  category: string;
};

export type PermissionTemplate = {
  key: string;
  label: string;
  permissions: string[];
};

export type PermissionsCatalog = {
  permissions: PermissionEntry[];
  templates: PermissionTemplate[];
};

export function getPermissions() {
  return apiFetch<PermissionsCatalog>("/admin/permissions");
}

// API Keys
export function getApiKeys() {
  return apiFetch<ApiKeySummary[]>("/admin/api-keys");
}

export function createApiKey(body: { name: string; permissions: string[] }) {
  return apiFetch<CreateApiKeyResponse>("/admin/api-keys", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function revokeApiKey(id: string) {
  return apiFetch(`/admin/api-keys/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

// XRPC (public, no auth needed)
export async function xrpcQuery<T = unknown>(
  method: string,
  params?: Record<string, string>,
): Promise<T> {
  const search = params ? `?${new URLSearchParams(params)}` : "";
  const res = await fetch(
    `${BASE_PATH}/xrpc/${encodeURIComponent(method)}${search}`,
  );
  if (!res.ok) {
    const text = await res.text().catch(() => res.statusText);
    let message = text;
    try {
      const parsed = JSON.parse(text);
      message = errorMessage(parsed) ?? message;
    } catch {
      /* not JSON, use raw text */
    }
    throw new ApiError(res.status, message);
  }
  return res.json();
}

// Admin records browsing
export function getAdminRecords(
  collection: string,
  limit?: number,
  cursor?: string,
) {
  const params = new URLSearchParams({ collection });
  if (limit) params.set("limit", String(limit));
  if (cursor) params.set("cursor", cursor);
  return apiFetch<AdminListRecordsResponse>(`/admin/records?${params}`);
}

export function deleteRecord(uri: string) {
  return apiFetch(`/admin/records?${new URLSearchParams({ uri })}`, {
    method: "DELETE",
  });
}

export function getAdminSpaces(limit?: number, cursor?: string) {
  const params = new URLSearchParams();
  if (limit) params.set("limit", String(limit));
  if (cursor) params.set("cursor", cursor);
  return apiFetch<AdminListSpacesResponse>(`/admin/spaces?${params}`);
}

export function getRetiredSpaces() {
  return apiFetch<RetiredSpacesResponse>("/admin/spaces/retired-policies");
}

/** Give a space in a retired policy shape a policy. */
export function convertRetiredSpace(
  id: string,
  to: "memberspace" | "managedspace",
  managingApp?: string,
) {
  return apiFetch<{
    uri: string;
    policy: unknown;
    droppedAllowedApps?: string[];
  }>(`/admin/spaces/${encodeURIComponent(id)}/convert`, {
    method: "POST",
    body: JSON.stringify({ to, managingApp }),
  });
}

export function getAdminSpace(id: string) {
  return apiFetch<AdminSpaceDetail>(`/admin/spaces/${encodeURIComponent(id)}`);
}

/** Reading a space's records is written to the event log. */
export function getAdminSpaceRecords(
  id: string,
  options: {
    repo?: string;
    collection?: string;
    limit?: number;
    cursor?: string;
  } = {},
) {
  const params = new URLSearchParams();
  if (options.repo) params.set("repo", options.repo);
  if (options.collection) params.set("collection", options.collection);
  if (options.limit) params.set("limit", String(options.limit));
  if (options.cursor) params.set("cursor", options.cursor);
  return apiFetch<AdminListSpaceRecordsResponse>(
    `/admin/spaces/${encodeURIComponent(id)}/records?${params}`,
  );
}

/** Opening this URL is written to the event log. */
export function adminSpaceBlobUrl(id: string, cid: string) {
  return `${BASE_PATH}/admin/spaces/${encodeURIComponent(id)}/blob?${new URLSearchParams({ cid })}`;
}

export const SPACE_ACCESS_GRANT_REQUIRED = "SpaceAccessGrantRequired";
export const SPACE_INSPECTOR_DISABLED = "SpaceInspectorDisabled";

export function getInspectorStatus() {
  return apiFetch<InspectorStatus>("/admin/spaces/inspector");
}

/** The caller's active grant covering an account's records, if any. */
export function getAccountAccess(did: string) {
  return apiFetch<{ grant: AccessGrant | null }>(
    `/admin/accounts/${encodeURIComponent(did)}/access`,
  );
}

/** The caller's active grant covering a space's page, if any. */
export function getSpaceAccess(id: string) {
  return apiFetch<{ grant: AccessGrant | null }>(
    `/admin/spaces/${encodeURIComponent(id)}/access`,
  );
}

export function listAccessGrants(active = true) {
  return apiFetch<{ grants: AccessGrant[] }>(
    `/admin/spaces/access-grants?active=${active}`,
  );
}

export function createAccessGrant(body: {
  scope: GrantScope;
  target: string;
  reason: string;
  duration_minutes: number;
}) {
  return apiFetch<AccessGrant>("/admin/spaces/access-grants", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function revokeAccessGrant(id: string) {
  return apiFetch<AccessGrant>(
    `/admin/spaces/access-grants/${encodeURIComponent(id)}`,
    { method: "DELETE" },
  );
}

/** One page of the reads made under a grant, oldest first. */
export function getGrantReads(id: string, cursor?: string) {
  const params = new URLSearchParams();
  if (cursor) params.set("cursor", cursor);
  const qs = params.toString();
  return apiFetch<{ events: EventLogEntry[]; cursor?: string }>(
    `/admin/spaces/access-grants/${encodeURIComponent(id)}/reads${qs ? `?${qs}` : ""}`,
  );
}

export function getAccountSpaces(did: string) {
  return apiFetch<{ spaces: AdminAccountSpace[] }>(
    `/admin/accounts/${encodeURIComponent(did)}/spaces`,
  );
}

/** Reading an account's records is written to the event log. */
export function getAccountSpaceRecords(
  did: string,
  options: {
    space?: string;
    collection?: string;
    limit?: number;
    cursor?: string;
  } = {},
) {
  const params = new URLSearchParams();
  if (options.space) params.set("space", options.space);
  if (options.collection) params.set("collection", options.collection);
  if (options.limit) params.set("limit", String(options.limit));
  if (options.cursor) params.set("cursor", options.cursor);
  return apiFetch<{ records: AdminAccountRecord[]; cursor?: string }>(
    `/admin/accounts/${encodeURIComponent(did)}/space-records?${params}`,
  );
}

// Checks a collection's stored records against its accounts' PDSes. A dry
// run only reports; otherwise the records the PDSes no longer hold are
// deleted, through the delete hook.
export function reconcileCollection(collection: string, dryRun: boolean) {
  return apiFetch<{ job_id: string }>("/admin/records/collection/reconcile", {
    method: "POST",
    body: JSON.stringify({ collection, dry_run: dryRun }),
  });
}

export function deleteCollectionRecords(collection: string) {
  return apiFetch<{ job_id: string }>(
    `/admin/records/collection?${new URLSearchParams({ collection })}`,
    { method: "DELETE" },
  );
}

export interface EventPurgeFilter {
  event_type?: string;
  category?: string;
  severity?: string;
  subject?: string;
  before?: string;
  after?: string;
}

// Strips blank/undefined entries so `countEvents` and `purgeEvents` always
// agree on what "no filter" means for a field — an explicit `""` (e.g. a
// filter typed in then cleared) must be treated the same as an absent key,
// not sent as a literal empty-string filter.
function cleanEventPurgeFilter(
  filter: EventPurgeFilter,
): Record<string, string> {
  const cleaned: Record<string, string> = {};
  for (const [key, value] of Object.entries(filter)) {
    if (value) cleaned[key] = value;
  }
  return cleaned;
}

export function countEvents(filter: EventPurgeFilter) {
  const params = new URLSearchParams(cleanEventPurgeFilter(filter));
  return apiFetch<{ count: number }>(`/admin/events/count?${params}`);
}

export function purgeEvents(filter: EventPurgeFilter) {
  return apiFetch<{ job_id: string }>("/admin/events/purge", {
    method: "POST",
    body: JSON.stringify(cleanEventPurgeFilter(filter)),
  });
}

// Database (SQLite disk reclamation)
export interface DatabaseDiskReport {
  db_bytes: number;
  wal_bytes: number;
  // `null` means free space could not be measured — NOT that it measured
  // zero. Render that case as "unknown", never as "0 B".
  db_fs_free: number | null;
  temp_fs_free: number | null;
  // Whether the database and temp directories share a filesystem, which
  // changes how much headroom a VACUUM needs (1.2x vs 2.2x the db size).
  same_filesystem: boolean;
  db_path: string;
  temp_path: string;
}

export interface VacuumResult {
  status: "ok" | "failed";
  at: string;
  db_bytes_before: number;
  db_bytes_after: number;
  reclaimed_bytes: number;
  error: string | null;
}

export type VacuumFeasibility =
  | { status: "ok" }
  | { status: "insufficient"; needed: number; available: number; path: string }
  | { status: "unknown"; path: string };

export interface DatabaseStatus {
  backend: "sqlite" | "postgres";
  disk: DatabaseDiskReport | null;
  feasibility: VacuumFeasibility | null;
  vacuum: {
    requested_at: string | null;
    attempt_started_at: string | null;
    completed_at: string | null;
    last_result: VacuumResult | null;
  };
  journal_size_limit: number;
  checkpoint: {
    at: string;
    busy: boolean;
    wal_frames: number;
    checkpointed_frames: number;
  } | null;
  checkpoint_interval_secs: number;
}

export function getDatabaseStatus() {
  return apiFetch<DatabaseStatus>("/admin/database/status");
}

export function scheduleVacuum() {
  return apiFetch<{ scheduled: boolean }>("/admin/database/vacuum/schedule", {
    method: "POST",
  });
}

export function cancelVacuum() {
  return apiFetch<{ scheduled: boolean }>("/admin/database/vacuum/schedule", {
    method: "DELETE",
  });
}

// Jetstream

export interface JetstreamStatus {
  protocol: "v2" | "v1" | null;
  host: string | null;
  connected: boolean;
  compression: boolean;
  dictionary_id: number | null;
  /** The newest event that it and every event before it have been applied. Null on v1, which has no seq. */
  applied_seq: number | null;
  applied_time_us: number | null;
  lag_ms: number | null;
  /** Events waiting in each worker's queue, not counting the one being applied. */
  worker_queue_depths: number[];
  /** Per worker, when its current job started (unix ms); null when idle. */
  worker_busy_since_ms: (number | null)[];
  /** Server time at the snapshot (unix ms); age busy workers against this. */
  now_ms: number;
}

export function getJetstreamStatus() {
  return apiFetch<JetstreamStatus>("/admin/jetstream/status");
}

// Telemetry

export interface TelemetrySettings {
  mode: "off" | "manual" | "auto";
  contact: string | null;
  lexicon_names: boolean;
  lexicon_structure: boolean;
  lexicon_documents: boolean;
  instance_id: string | null;
  collector_url: string;
  /** Whether anyone has ever answered the telemetry question on this
   * instance. False only for instances predating the setup wizard's
   * telemetry step, which is what the dashboard prompt exists to catch. */
  prompted: boolean;
  /** Whether the hosting platform has made a daily report mandatory. Its
   * settings are then fixed, and the API refuses changes to them. */
  managed: boolean;
}

export interface TelemetryBenchmarkEntry {
  p50: number;
  value: number;
  percentile: number;
}

export interface TelemetryBenchmarks {
  cohort_size: number;
  metrics: Record<string, TelemetryBenchmarkEntry>;
}

/** Every field optional: an omitted field means unchanged. */
export interface TelemetryUpdate {
  mode?: "off" | "manual" | "auto";
  contact?: string;
  lexicon_names?: boolean;
  lexicon_structure?: boolean;
  lexicon_documents?: boolean;
}

export function getTelemetry() {
  return apiFetch<TelemetrySettings>("/admin/settings/telemetry");
}

export function updateTelemetry(body: TelemetryUpdate) {
  return apiFetch<TelemetrySettings>("/admin/settings/telemetry", {
    method: "PUT",
    body: JSON.stringify(body),
  });
}

/** Record that the telemetry question has been answered, without changing the
 * answer. Saving any telemetry setting stamps this too; this is the path for
 * declining — in the setup wizard or by dismissing the dashboard prompt. */
export function dismissTelemetryPrompt() {
  return apiFetch<TelemetrySettings>("/admin/settings/telemetry/dismiss", {
    method: "POST",
  });
}

export function getTelemetryPreview() {
  return apiFetch<Record<string, unknown>>("/admin/settings/telemetry/preview");
}

export function sendTelemetry() {
  return apiFetch<{ sent: boolean; benchmarks: TelemetryBenchmarks | null }>(
    "/admin/settings/telemetry/send",
    { method: "POST" },
  );
}

// Script Variables
export function getScriptVariables() {
  return apiFetch<ScriptVariableSummary[]>("/admin/script-variables");
}

export function upsertScriptVariable(body: { key: string; value: string }) {
  return apiFetch("/admin/script-variables", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function deleteScriptVariable(key: string) {
  return apiFetch(`/admin/script-variables/${encodeURIComponent(key)}`, {
    method: "DELETE",
  });
}

// Settings
export function getSettings() {
  return apiFetch<SettingEntry[]>("/admin/settings");
}

export type DbInfo = {
  backend: "sqlite" | "postgres";
  server_max_connections: number | null;
  main_pool_size: number;
  backfill_pool_size: number;
  restart_recommended: boolean;
};

export function getDbInfo() {
  return apiFetch<DbInfo>("/admin/settings/db-info");
}

export type CallerBudgetsStatus = {
  chosen: "per_caller" | "shared";
  effective: "per_caller" | "shared";
  trusted_proxies_configured: boolean;
};

export function getCallerBudgets() {
  return apiFetch<CallerBudgetsStatus>("/admin/settings/caller-budgets");
}

export function upsertSetting(key: string, value: string) {
  return apiFetch(`/admin/settings/${encodeURIComponent(key)}`, {
    method: "PUT",
    body: JSON.stringify({ value }),
  });
}

export function deleteSetting(key: string) {
  return apiFetch(`/admin/settings/${encodeURIComponent(key)}`, {
    method: "DELETE",
  });
}

export async function uploadLogo(file: File) {
  const formData = new FormData();
  formData.append("file", file);
  const res = await fetch(`${BASE_PATH}/admin/settings/logo`, {
    method: "PUT",
    body: formData,
    credentials: "same-origin",
  });
  if (!res.ok) {
    const text = await res.text().catch(() => res.statusText);
    let message = text;
    try {
      const parsed = JSON.parse(text);
      message = errorMessage(parsed) ?? message;
    } catch {
      /* not JSON, use raw text */
    }
    throw new ApiError(res.status, message);
  }
}

export function deleteLogo() {
  return apiFetch("/admin/settings/logo", { method: "DELETE" });
}

// Feature Flags
export type FeatureFlag = {
  key: string;
  name: string;
  description: string;
  enabled: boolean;
  /** The hosting platform fixes this flag, so it can't be changed here. */
  locked: boolean;
};

export function getFeatureFlags() {
  return apiFetch<FeatureFlag[]>("/admin/feature-flags");
}

export function setFeatureFlag(key: string, enabled: boolean) {
  return apiFetch<FeatureFlag>(
    `/admin/feature-flags/${encodeURIComponent(key)}`,
    {
      method: "PUT",
      body: JSON.stringify({ enabled }),
    },
  );
}

// Proxy config
export type ProxyRouting = "authority" | "serviceproxy";

export type ProxyConfig = {
  mode: "disabled" | "open" | "allowlist" | "blocklist";
  nsids: string[];
  /**
   * Omitted on save means "leave unchanged" — the server preserves the stored
   * value rather than resetting it, so a form that only edits the mode cannot
   * silently revert routing.
   */
  routing?: ProxyRouting;
};

export function getProxyConfig() {
  return apiFetch<ProxyConfig>("/admin/settings/xrpc-proxy");
}

export function updateProxyConfig(config: ProxyConfig) {
  return apiFetch("/admin/settings/xrpc-proxy", {
    method: "PUT",
    body: JSON.stringify(config),
  });
}

// Labelers
export function getLabelers() {
  return apiFetch<LabelerSummary[]>("/admin/labelers");
}

export function addLabeler(body: { did: string }) {
  return apiFetch("/admin/labelers", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function updateLabeler(did: string, body: { status: string }) {
  return apiFetch(`/admin/labelers/${encodeURIComponent(did)}`, {
    method: "PATCH",
    body: JSON.stringify(body),
  });
}

export function deleteLabeler(did: string) {
  return apiFetch(`/admin/labelers/${encodeURIComponent(did)}`, {
    method: "DELETE",
  });
}

// API Clients
export function getApiClients() {
  return apiFetch<ApiClientSummary[]>("/admin/api-clients");
}

export function getApiClient(id: string) {
  return apiFetch<ApiClientSummary>(
    `/admin/api-clients/${encodeURIComponent(id)}`,
  );
}

export function createApiClient(body: {
  name: string;
  client_id_url: string;
  client_uri: string;
  redirect_uris: string[];
  scopes?: string;
  client_type?: string;
  allowed_origins?: string[];
  rate_limit_enabled?: boolean;
  rate_limit_capacity?: number | null;
  rate_limit_refill_rate?: number | null;
  require_space_consent?: boolean;
}) {
  return apiFetch<CreateApiClientResponse>("/admin/api-clients", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function updateApiClient(
  id: string,
  body: {
    name?: string;
    client_uri?: string;
    redirect_uris?: string[];
    scopes?: string;
    allowed_origins?: string[] | null;
    rate_limit_enabled?: boolean;
    rate_limit_capacity?: number | null;
    rate_limit_refill_rate?: number | null;
    is_active?: boolean;
    require_space_consent?: boolean;
  },
) {
  return apiFetch(`/admin/api-clients/${encodeURIComponent(id)}`, {
    method: "PUT",
    body: JSON.stringify(body),
  });
}

export function deleteApiClient(id: string) {
  return apiFetch(`/admin/api-clients/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

// API client AT Protocol authentication key (private_key_jwt confidentiality)
export function getApiClientAuthKey(id: string) {
  return apiFetch<ApiClientAuthKey>(
    `/admin/api-clients/${encodeURIComponent(id)}/auth-key`,
  );
}

export function provisionApiClientAuthKey(id: string) {
  return apiFetch<ApiClientAuthKey>(
    `/admin/api-clients/${encodeURIComponent(id)}/auth-key`,
    { method: "POST" },
  );
}

export function recheckApiClientAuthKey(id: string) {
  return apiFetch<ApiClientAuthProbe>(
    `/admin/api-clients/${encodeURIComponent(id)}/auth-key/recheck`,
    { method: "POST" },
  );
}

export function rotateApiClientAuthKey(id: string, immediate = false) {
  return apiFetch<KeyRotationResult>(
    `/admin/api-clients/${encodeURIComponent(id)}/auth-key/rotate`,
    { method: "POST", body: JSON.stringify({ immediate }) },
  );
}

export function listApiClientAuthKeys(id: string) {
  return apiFetch<ApiClientAuthKeysResponse>(
    `/admin/api-clients/${encodeURIComponent(id)}/auth-keys`,
  );
}

export function revokeApiClientAuthKey(id: string, kid: string) {
  return apiFetch<RevokeApiClientAuthKeyResult>(
    `/admin/api-clients/${encodeURIComponent(id)}/auth-key/${encodeURIComponent(kid)}`,
    { method: "DELETE" },
  );
}

export function revokeAllApiClientAuthKeys(id: string) {
  return apiFetch<RevokeAllApiClientAuthKeysResult>(
    `/admin/api-clients/${encodeURIComponent(id)}/auth-keys`,
    { method: "DELETE" },
  );
}

export function listApiClientSecrets(id: string) {
  return apiFetch<{ secrets: ApiClientSecret[] }>(
    `/admin/api-clients/${encodeURIComponent(id)}/secrets`,
  );
}

export function createApiClientSecret(id: string, label: string) {
  return apiFetch<CreatedApiClientSecret>(
    `/admin/api-clients/${encodeURIComponent(id)}/secrets`,
    { method: "POST", body: JSON.stringify({ label }) },
  );
}

export function revokeApiClientSecret(id: string, secretId: string) {
  return apiFetch<RevokeApiClientSecretResult>(
    `/admin/api-clients/${encodeURIComponent(id)}/secrets/${encodeURIComponent(secretId)}`,
    { method: "DELETE" },
  );
}

export function rotateInstanceOauthKey(immediate = false) {
  return apiFetch<KeyRotationResult>("/admin/oauth/instance-key/rotate", {
    method: "POST",
    body: JSON.stringify({ immediate }),
  });
}

export function listInstanceOauthKeys() {
  return apiFetch<InstanceOauthKeysResponse>("/admin/oauth/instance-key");
}

export function revokeInstanceOauthKey(kid: string) {
  return apiFetch<RevokeInstanceKeyResult>(
    `/admin/oauth/instance-key/${encodeURIComponent(kid)}`,
    { method: "DELETE" },
  );
}

// Event Logs
export function getEvents(params?: {
  category?: string;
  severity?: string;
  subject?: string;
  cursor?: string;
  limit?: number;
}) {
  const searchParams = new URLSearchParams();
  if (params?.category) searchParams.set("category", params.category);
  if (params?.severity) searchParams.set("severity", params.severity);
  if (params?.subject) searchParams.set("subject", params.subject);
  if (params?.cursor) searchParams.set("cursor", params.cursor);
  if (params?.limit) searchParams.set("limit", String(params.limit));
  const qs = searchParams.toString();
  return apiFetch<EventsListResponse>(`/admin/events${qs ? `?${qs}` : ""}`);
}

// External Accounts
export function getExternalProviders() {
  return apiFetch<ExternalProvider[]>("/external-auth/providers");
}

export function getLinkedAccounts() {
  return apiFetch<LinkedAccount[]>("/external-auth/accounts");
}

export function authorizeExternal(pluginId: string, redirectUri: string) {
  const params = new URLSearchParams({ redirect_uri: redirectUri });
  return apiFetch<AuthorizeResponse>(
    `/external-auth/${encodeURIComponent(pluginId)}/authorize?${params}`,
  );
}

export function unlinkExternal(pluginId: string) {
  return apiFetch<UnlinkResponse>(
    `/external-auth/${encodeURIComponent(pluginId)}/unlink`,
    { method: "POST" },
  );
}

export function refreshExternalAccount(pluginId: string) {
  return apiFetch<RefreshResponse>(
    `/external-auth/${encodeURIComponent(pluginId)}/refresh`,
    { method: "POST" },
  );
}

export function connectWithConfig(
  pluginId: string,
  config: Record<string, unknown>,
) {
  return apiFetch<ConnectResponse>(
    `/external-auth/${encodeURIComponent(pluginId)}/connect`,
    { method: "POST", body: JSON.stringify({ config }) },
  );
}

// Plugins
import type {
  PluginSummary,
  PluginsListResponse,
  OfficialPluginsListResponse,
  PluginType,
  PluginDependency,
  CapabilityReport,
  ShippedLexicon,
  LifecycleState,
} from "@/types/plugins";
export type {
  PluginSummary,
  PluginsListResponse,
  OfficialPluginSummary,
  OfficialPluginsListResponse,
  ReleaseEntry,
  ChannelEntry,
  LifecycleState,
  PluginRegistryStatus,
} from "@/types/plugins";

export function getPlugins() {
  return apiFetch<PluginsListResponse>("/admin/plugins");
}

/** A HappyView version the update check found. */
export interface HappyViewOffer {
  version: string;
  channel: string;
  /** The release notes. */
  releaseUrl: string | null;
  upgradeGuideUrl: string;
  /** Always `routine` until releases can be marked as security fixes. */
  severity: "routine" | "security";
}

/** What `/admin/update-status` says about this instance's version. */
export interface UpdateStatus {
  state: "unknown" | "current" | "available" | "disabled" | "dev";
  current: string;
  channel: string | null;
  /** A newer version on this instance's own channel. */
  available: HappyViewOffer | null;
  /** A version on another line worth knowing about, never an upgrade
   * offer: a prerelease's version released as stable, or a new major. */
  otherLine: HappyViewOffer | null;
  checkedAt: string | null;
  lastError: string | null;
  /** A hosting platform upgrades this instance. */
  managed: boolean;
}

export function getUpdateStatus() {
  return apiFetch<UpdateStatus>("/admin/update-status");
}

/** A registry project and which of its versions: a channel to follow
 * (`latest` when neither is named) or one version to pin. */
export interface RegistryProjectRef {
  did: string;
  name: string;
  channel?: string;
  version?: string;
  /** The version a preview showed. The server refuses with 409 when the
   * project now resolves to another, so nothing unreviewed is installed. */
  expected_version?: string;
}

/** Another version of the project a registry install came from. Empty keeps
 * what it has: the channel it follows, or its pinned version.
 * `expected_version` is as on {@link RegistryProjectRef}. */
export type RegistrySelector = { expected_version?: string } & (
  | { channel?: never; version?: never }
  | { channel: string; version?: never }
  | { version: string; channel?: never }
);

/** The version a registry preview resolved to, to send back as
 * `expected_version`. */
export function previewedVersion(preview: PluginPreview): string {
  return preview.registry?.version ?? preview.version;
}

/** Where a plugin comes from: a manifest URL, or a registry project. A
 * registry plugin is checked against its CIDs, so it takes no `sha256`. */
export type PluginOrigin =
  { url: string; sha256?: string } | { registry: RegistryProjectRef };

/** What a request consents to: each capability, the collections each
 * record-script capability reaches, and each lexicon the plugin ships. */
export interface Acceptance {
  accepted_capabilities: string[];
  accepted_collections: Record<string, string[]>;
  accepted_lexicons: string[];
  accepted_hosts: string[];
}

/** The preview a request was made from, which the server refuses it for if
 * anything the preview showed has changed since. */
export interface Previewed {
  preview_digest?: string;
}

export function addPlugin(
  body: PluginOrigin &
    Partial<Acceptance> &
    Previewed & { update_lexicons?: string[] },
) {
  return apiFetch<PluginSummary>("/admin/plugins", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export type LexiconDisposal = "keep" | "remove";

function disposalQuery(lexicons: Record<string, LexiconDisposal>): string {
  const params = new URLSearchParams();
  for (const disposal of ["keep", "remove"] as const) {
    const ids = Object.keys(lexicons).filter((l) => lexicons[l] === disposal);
    if (ids.length > 0) params.set(`${disposal}_lexicons`, ids.join(","));
  }
  return params.size > 0 ? `?${params}` : "";
}

/** `lexicons` says, for each lexicon the plugin installed, whether it stays
 * as the operator's own or goes with its indexed records. */
export function removePlugin(
  id: string,
  lexicons: Record<string, LexiconDisposal> = {},
) {
  return apiFetch(
    `/admin/plugins/${encodeURIComponent(id)}${disposalQuery(lexicons)}`,
    { method: "DELETE" },
  );
}

/** Keeps or removes lexicons the plugin no longer ships. */
export function releaseDroppedLexicons(
  id: string,
  lexicons: Record<string, LexiconDisposal>,
) {
  return apiFetch(
    `/admin/plugins/${encodeURIComponent(id)}/dropped-lexicons${disposalQuery(lexicons)}`,
    { method: "POST" },
  );
}

export function reloadPlugin(
  id: string,
  body?:
    | ({ url?: string } & Partial<Acceptance> & Previewed)
    | ({ registry: RegistrySelector } & Partial<Acceptance> & Previewed),
) {
  return apiFetch<PluginSummary>(
    `/admin/plugins/${encodeURIComponent(id)}/reload`,
    {
      method: "POST",
      body: body ? JSON.stringify(body) : undefined,
    },
  );
}

export function getOfficialPlugins() {
  return apiFetch<OfficialPluginsListResponse>("/admin/plugins/official");
}

export function checkPluginUpdate(id: string) {
  return apiFetch<PluginSummary>(
    `/admin/plugins/${encodeURIComponent(id)}/check-update`,
    { method: "POST" },
  );
}

export interface PluginSecretsResponse {
  plugin_id: string;
  secrets: Record<string, string>;
}

export function getPluginSecrets(id: string) {
  return apiFetch<PluginSecretsResponse>(
    `/admin/plugins/${encodeURIComponent(id)}/secrets`,
  );
}

export function updatePluginSecrets(
  id: string,
  secrets: Record<string, string>,
) {
  return apiFetch<void>(`/admin/plugins/${encodeURIComponent(id)}/secrets`, {
    method: "PUT",
    body: JSON.stringify({ secrets }),
  });
}

export interface PluginAllowedHostsResponse {
  hosts: string[];
}

export function getPluginAllowedHosts(id: string) {
  return apiFetch<PluginAllowedHostsResponse>(
    `/admin/plugins/${encodeURIComponent(id)}/allowed-hosts`,
  );
}

export function updatePluginAllowedHosts(id: string, hosts: string[]) {
  return apiFetch<PluginAllowedHostsResponse>(
    `/admin/plugins/${encodeURIComponent(id)}/allowed-hosts`,
    { method: "PUT", body: JSON.stringify({ hosts }) },
  );
}

/** A setting a plugin's manifest declares. */
export type PluginSettingDefinition = {
  key: string;
  name: string;
  description?: string | null;
} & (
  | { type: "string"; default?: string | null }
  | { type: "bool"; default?: boolean | null }
  | {
      type: "number";
      default?: number | null;
      min?: number | null;
      max?: number | null;
    }
  | { type: "list"; default?: string[] | null }
  | { type: "enum"; options: string[]; default?: string | null }
);

export interface PluginSettingsResponse {
  definitions: PluginSettingDefinition[];
  /** What the plugin reads: the stored value, or the default. */
  values: Record<string, unknown>;
  /** Only what the operator set. */
  stored: Record<string, unknown>;
}

export function getPluginSettings(id: string) {
  return apiFetch<PluginSettingsResponse>(
    `/admin/plugins/${encodeURIComponent(id)}/settings`,
  );
}

/** Replace the stored settings. A key left out, or null, reads its default. */
export function updatePluginSettings(
  id: string,
  values: Record<string, unknown>,
) {
  return apiFetch<PluginSettingsResponse>(
    `/admin/plugins/${encodeURIComponent(id)}/settings`,
    { method: "PUT", body: JSON.stringify({ values }) },
  );
}

export interface SecretDefinition {
  key: string;
  name: string;
  description: string | null;
}

export interface PluginPreview {
  id: string;
  name: string;
  version: string;
  description: string | null;
  icon_url: string | null;
  banner_url: string | null;
  auth_type: string;
  required_secrets: SecretDefinition[];
  manifest_url: string;
  wasm_url: string;
  plugin_type: PluginType;
  namespace: string | null;
  dependencies: PluginDependency[];
  allowed_hosts: string[];
  capabilities: CapabilityReport;
  /** Every lexicon the plugin ships, and what installing it would do here. */
  lexicons: ShippedLexicon[];
  sha256: string;
  /** Sent back with the install or reload made from this preview. */
  preview_digest: string;
  /** The registry version a registry preview resolved to. */
  registry?: PreviewRegistry;
}

export interface PreviewRegistry {
  did: string;
  name: string;
  channel: string | null;
  version: string;
  version_uri: string;
  state: LifecycleState;
}

export function previewPlugin(
  origin: string | { url: string } | { registry: RegistryProjectRef },
  signal?: AbortSignal,
) {
  const body = typeof origin === "string" ? { url: origin } : origin;
  return apiFetch<PluginPreview>("/admin/plugins/preview", {
    method: "POST",
    body: JSON.stringify(body),
    signal,
  });
}

// ---------------------------------------------------------------------------
// Dead Letters
// ---------------------------------------------------------------------------

export function getDeadLetters(params?: {
  collection?: string;
  resolved?: string;
  cursor?: string;
  limit?: number;
}) {
  const searchParams = new URLSearchParams();
  if (params?.collection) searchParams.set("collection", params.collection);
  if (params?.resolved) searchParams.set("resolved", params.resolved);
  if (params?.cursor) searchParams.set("cursor", params.cursor);
  if (params?.limit) searchParams.set("limit", String(params.limit));
  const qs = searchParams.toString();
  return apiFetch<DeadLettersListResponse>(
    `/admin/dead-letters${qs ? `?${qs}` : ""}`,
  );
}

export function getDeadLetterCount(resolved?: string) {
  const searchParams = new URLSearchParams();
  if (resolved) searchParams.set("resolved", resolved);
  const qs = searchParams.toString();
  return apiFetch<DeadLetterCountResponse>(
    `/admin/dead-letters/count${qs ? `?${qs}` : ""}`,
  );
}

export function getDeadLetter(id: string) {
  return apiFetch<DeadLetterDetail>(
    `/admin/dead-letters/${encodeURIComponent(id)}`,
  );
}

export function retryDeadLetter(id: string) {
  return apiFetch(`/admin/dead-letters/${encodeURIComponent(id)}/retry`, {
    method: "POST",
  });
}

export function reindexDeadLetter(id: string) {
  return apiFetch(`/admin/dead-letters/${encodeURIComponent(id)}/reindex`, {
    method: "POST",
  });
}

export function dismissDeadLetter(id: string) {
  return apiFetch(`/admin/dead-letters/${encodeURIComponent(id)}/dismiss`, {
    method: "POST",
  });
}

export function bulkDismissDeadLetters(body: {
  ids?: string[];
  all?: boolean;
  collection?: string;
}) {
  return apiFetch<BulkActionResponse>("/admin/dead-letters/bulk/dismiss", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function bulkRetryDeadLetters(body: {
  ids?: string[];
  all?: boolean;
  collection?: string;
}) {
  return apiFetch<BulkItemsResponse>("/admin/dead-letters/bulk/retry", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function bulkReindexDeadLetters(body: {
  ids?: string[];
  all?: boolean;
  collection?: string;
}) {
  return apiFetch<BulkItemsResponse>("/admin/dead-letters/bulk/reindex", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

// Scripts (trigger-keyed)
/** A script on a plugin hook nothing installed reaches. */
export interface DerelictHook {
  trigger_id: string;
  plugin_id: string;
  hook: string;
  reason: "plugin_not_installed" | "hook_not_declared";
  /** The project file, for a script that has one. */
  path?: string;
}

export function getDerelictHooks() {
  return apiFetch<DerelictHook[]>("/admin/scripts/derelict-hooks");
}

export function getScripts(opts?: { suffix?: string }) {
  const params = new URLSearchParams();
  if (opts?.suffix) params.set("suffix", opts.suffix);
  const qs = params.toString();
  return apiFetch<Script[]>(`/admin/scripts${qs ? `?${qs}` : ""}`);
}

/** The languages a script can be written in: the installed interpreters'. */
export function getScriptLanguages() {
  return apiFetch<ScriptLanguage[]>("/admin/scripts/languages");
}

export function getEditorDeclarations(language: string) {
  return apiFetch<EditorDeclarations>(
    `/admin/editor/declarations?language=${encodeURIComponent(language)}`,
  );
}

export function getScript(id: string) {
  return apiFetch<Script>(`/admin/scripts/${encodeURIComponent(id)}`);
}

export function upsertScript(body: UpsertScriptBody) {
  return apiFetch<Script>("/admin/scripts", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function patchScript(id: string, body: PatchScriptBody) {
  return apiFetch<Script>(`/admin/scripts/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify(body),
  });
}

export function deleteScript(id: string) {
  return apiFetch(`/admin/scripts/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

/**
 * Preview (or, with `apply`, perform) the v3 codemod on a stored script.
 * `CodemodRequestBody` says what each flag needs.
 */
export function codemodScript(
  id: string,
  apply?: boolean,
  allowMarkers?: boolean,
) {
  const body: CodemodRequestBody = {};
  if (apply) body.apply = true;
  if (allowMarkers) body.allow_markers = true;
  return apiFetch<CodemodResult>(
    `/admin/scripts/${encodeURIComponent(id)}/codemod`,
    {
      method: "POST",
      body: JSON.stringify(body),
    },
  );
}

/**
 * Preview the v3 codemod on text the server does not hold: an editor's unsaved
 * body, or a script that has never been saved.
 */
export function previewCodemodDraft(id: string, source: string) {
  const body: CodemodRequestBody = { source };
  return apiFetch<CodemodResult>(
    `/admin/scripts/${encodeURIComponent(id)}/codemod`,
    {
      method: "POST",
      body: JSON.stringify(body),
    },
  );
}

/**
 * Whether a save failed because the body still references removed v2 globals,
 * the one save error the Migrate dialog can resolve.
 */
export function isUnmigratedRefusal(e: unknown): boolean {
  return e instanceof ApiError && e.removedGlobals !== undefined;
}

// Setup
export interface SetupStatus {
  identity_mode:
    "did_web" | "did_plc" | "attach_account" | "not_exposed" | null;
  identity_configured: boolean;
  plc_verified: boolean;
  setup_complete: boolean;
}

export interface ServiceIdentityResponse {
  mode: string;
  did: string | null;
  attached_account_did: string | null;
  setup_complete: boolean;
  created_at: string;
  updated_at: string;
}

export interface ServiceEntry {
  id: number;
  fragment_id: string;
  service_type: string;
  access_mode: string;
  created_at: string;
  updated_at: string;
}

export function getSetupStatus() {
  return apiFetch<SetupStatus>("/api/setup/status");
}

export function setSetupIdentity(body: {
  mode: string;
  did?: string;
  attached_account_did?: string;
}) {
  return apiFetch("/api/setup/identity", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function completeSetup() {
  return apiFetch("/api/setup/complete", { method: "POST" });
}

export interface ResolveResult {
  did: string;
  handle: string | null;
  display_name: string | null;
  avatar: string | null;
}

export function resolveSetupIdentity(q: string) {
  return apiFetch<ResolveResult[]>(
    `/api/setup/resolve?q=${encodeURIComponent(q)}`,
  );
}

export function confirmAttachAuth(body: { original_did: string }) {
  return apiFetch("/api/setup/attach-auth/confirm", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function plcRequest() {
  return apiFetch("/api/setup/plc/request", { method: "POST" });
}

export function plcSubmit(token: string) {
  return apiFetch("/api/setup/plc/submit", {
    method: "POST",
    body: JSON.stringify({ token }),
  });
}

/** Finish the attached account's PLC step if its DID document already lists this instance. */
export function plcCheck() {
  return apiFetch("/api/setup/plc/check", { method: "POST" });
}

export function plcRegister() {
  return apiFetch<{ did: string }>("/api/setup/plc/register", {
    method: "POST",
  });
}

// Service Identity
export function getServiceIdentity() {
  return apiFetch<ServiceIdentityResponse | null>("/admin/service-identity");
}

export function updateServiceIdentity(body: {
  mode: string;
  did?: string;
  signing_key_enc?: string;
  rotation_key_enc?: string;
  attached_account_did?: string;
}) {
  return apiFetch("/admin/service-identity", {
    method: "PUT",
    body: JSON.stringify(body),
  });
}

// Service Entries
export function getServiceEntries() {
  return apiFetch<ServiceEntry[]>("/admin/service-entries");
}

export function createServiceEntry(body: {
  fragment_id: string;
  service_type: string;
}) {
  return apiFetch<ServiceEntry>("/admin/service-entries", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function updateServiceEntry(
  id: number,
  body: {
    fragment_id?: string;
    service_type?: string;
    access_mode?: string;
  },
) {
  return apiFetch(`/admin/service-entries/${id}`, {
    method: "PUT",
    body: JSON.stringify(body),
  });
}

export function deleteServiceEntry(id: number) {
  return apiFetch(`/admin/service-entries/${id}`, { method: "DELETE" });
}

export function getServiceEntryXrpcs(id: number) {
  return apiFetch<string[]>(`/admin/service-entries/${id}/xrpcs`);
}

export function addServiceEntryXrpcs(id: number, lexicon_ids: string[]) {
  return apiFetch(`/admin/service-entries/${id}/xrpcs`, {
    method: "POST",
    body: JSON.stringify({ lexicon_ids }),
  });
}

export function removeServiceEntryXrpcs(id: number, lexicon_ids: string[]) {
  return apiFetch(`/admin/service-entries/${id}/xrpcs`, {
    method: "DELETE",
    body: JSON.stringify({ lexicon_ids }),
  });
}

export function getLexiconServices(lexiconId: string) {
  return apiFetch<ServiceEntry[]>(
    `/admin/lexicons/${encodeURIComponent(lexiconId)}/services`,
  );
}

// Service Entry PLC Sync
export function syncPlc() {
  return apiFetch("/admin/service-entries/sync-plc", { method: "POST" });
}

export function syncPlcRequest() {
  return apiFetch("/admin/service-entries/sync-plc/request", {
    method: "POST",
  });
}

export function syncPlcSubmit(token: string) {
  return apiFetch("/admin/service-entries/sync-plc/submit", {
    method: "POST",
    body: JSON.stringify({ token }),
  });
}
