import type { Acceptance, CataloguePlugin, InstalledPlugin, LexiconDisposal, PluginOrigin, PluginPreview, PluginSettings } from "./plugins";
import type {
  PermissionTemplate,
  CodemodResult,
  DerelictHook,
  MetricsStep,
  ScriptSeries,
  PublishTarget,
  OrphanedPublication,
  RuleInput,
  DatabaseStatus,
  DbInfo,
  FeatureFlag,
  InstanceDomain,
  InstanceSetting,
  InstanceInfo,
  IngestStatus,
  TelemetryChange,
  TelemetrySettings,
  UpdateStatus,
  JetstreamStatus,
  LinkedRepo,
  LinkedRepoInvite,
  OAuthKey,
  Permission,
  ApiClientInput,
  ApiClientPatch,
  AddedClientSecret,
  ClientSecret,
  ClientSigningKeys,
  ConfidentialityCheck,
  KeyRotation,
  KeyTakeover,
  RevokedClientSecret,
  ScriptInput,
  ScriptPatch,
  DeclarationFile,
  IngestMetric,
  ServiceIdentity,
  SpaceDetail,
  SpaceHandoffStatus,
  SpaceIdentity,
  SpaceIdentityChange,
  SpaceIdentityChanges,
  ExportedRotationKey,
  SpacePage,
  AccessGrant,
  AccountSpace,
  AccountSpaceRecord,
  GrantScope,
  InspectorStatus,
  RetiredSpaces,
  SpaceConversion,
  SpaceRecordPage,
  Totals,
  VerificationMethod,
  Labeler,
  PublishingRule,
  TeamMember,
  Caller,
  AdminApiKey,
  BulkOutcome,
  DeadLetterDetail,
  DeadLetterPage,
  DeadLetterQuery,
  DeadLetterTarget,
  MetricsWindow,
  Series,
  SeriesQuery,
  ScriptMetric,
  ScriptVariable,
  XrpcProxy,
  ApiClient,
  EventPage,
  EventPurgeFilter,
  CallerBudgets,
  EventQuery,
  IndexedRecord,
  Job,
  JobLogPage,
  JobPage,
  JobQuery,
  JobSchedule,
  LexiconDetail,
  LexiconSettingsPatch,
  LexiconSource,
  LexiconType,
  LexiconSummary,
  PublishResult,
  RecordDeletion,
  Resolution,
  RecordPage,
  RecordQuery,
  SaveResult,
  ScriptDetail,
  ScriptSummary,
  ServiceEntry,
  ValidationIssue, ProjectEdit } from "./types";

/**
 * Everything the lexicon and script screens ask of an instance.
 *
 * The screens hold this interface and nothing else, so the same screens run
 * on fixtures today and on a HappyView instance's admin API later. How a
 * request is authenticated is the adapter's business: see happyview.ts.
 */
export interface AdminApi {
  /** What this adapter can do beyond the basics. The screens hide what it can't. */
  readonly capabilities: AdminCapabilities;

  listLexicons(): Promise<LexiconSummary[]>;
  /**
   * One page of lexicons, searched, filtered and sorted by the instance
   * (HAP-623, happyview#610). An instance before that answers with every
   * lexicon, unfiltered, and no cursor: the caller filters what it gets.
   */
  listLexiconPage(query: LexiconQuery): Promise<{ lexicons: LexiconSummary[]; cursor: string | null }>;
  getLexicon(nsid: string): Promise<LexiconDetail>;
  /**
   * Upload or replace a lexicon document, keeping its stored settings. With
   * `create`, refuses one that already exists rather than replacing it.
   * Rejects with kind `invalid` and `issues` when it can't be stored.
   */
  saveLexicon(json: unknown, options?: { create?: boolean; indexed?: boolean; backfill?: boolean }): Promise<SaveResult>;
  publishLexicon(nsid: string): Promise<PublishResult>;
  /** Delete an uploaded lexicon, or stop following a network one. */
  /**
   * Remove a lexicon. A network one stops syncing and indexing; its records
   * stay unless `deleteRecords`, which starts a delete-collection job.
   */
  deleteLexicon(nsid: string, source: LexiconSource, options?: { deleteRecords?: boolean }): Promise<{ jobId?: string }>;
  updateLexiconSettings(nsid: string, patch: LexiconSettingsPatch): Promise<void>;
  /**
   * Look a lexicon up on the network (its authority's repo) without adding
   * it. Rejects with kind `not-found` or `invalid` when it doesn't resolve.
   * `signal` drops a stale lookup: its answer, if any, is never used.
   */
  resolveNetworkLexicon(nsid: string, signal?: AbortSignal): Promise<ResolvedNetworkLexicon>;
  /**
   * Follow a network lexicon. `indexed` and `backfill` are for record
   * lexicons; an indexed one backfills unless `backfill` is false, as adding
   * an uploaded lexicon does (decision, Nov 2).
   */
  addNetworkLexicon(nsid: string, options: { indexed?: boolean; backfill?: boolean }): Promise<AddedNetworkLexicon>;
  /** Fetch a followed network lexicon's schema from its authority again. */
  refetchNetworkLexicon(nsid: string): Promise<void>;

  /** Look the lexicon's `_lexicon` record up again. */
  checkLexiconDns(nsid: string): Promise<Resolution>;

  listLexiconServices(nsid: string): Promise<ServiceEntry[]>;
  /** Stop routing this lexicon through the service. The service itself stays in the DID document. */
  removeLexiconFromService(nsid: string, serviceId: string): Promise<void>;

  listRecords(nsid: string, query?: RecordQuery): Promise<RecordPage>;
  getRecord(uri: string): Promise<IndexedRecord>;
  deleteRecord(uri: string): Promise<void>;
  recordDeletion(nsid: string): Promise<RecordDeletion>;
  /** Delete every record in a collection, as a job. */
  deleteCollectionRecords(nsid: string): Promise<{ jobId: string }>;
  /** Check a collection's records against their PDSes, as a job. `apply` also deletes the ones the PDSes no longer hold. */
  reconcileCollection(nsid: string, options: { apply: boolean }): Promise<{ jobId: string }>;

  listScripts(): Promise<ScriptSummary[]>;
  getScript(id: string): Promise<ScriptDetail>;
  /** Scripts on plugin hooks that never run; none on a release without the route. */
  listDerelictHooks(): Promise<DerelictHook[]>;
  /**
   * The v3 codemod on a script: a preview of the stored body, or of `source`
   * when given (an editor's unsaved text). `apply` stores the rewrite;
   * `allowMarkers` lets it store one that still has markers.
   */
  migrateScript(id: string, options?: { source?: string; apply?: boolean; allowMarkers?: boolean }): Promise<CodemodResult>;

  /** HappyView's backfills (GET /admin/backfill/status): all of them, newest first; none where the instance has no backfill routes. */
  listBackfills(): Promise<Job[]>;
  /** The HappyView version the instance reports about itself (the public /config `version`); null if it doesn't say. */
  getRunningVersion(): Promise<string | null>;
  /**
   * Who backfills a collection (GET /admin/backfill/collections/{nsid}, since
   * 3.0.0-alpha.44): an executor's name (the network store) when it's
   * backfilled whole by its own job, so an account backfill of it does
   * nothing; null when HappyView's crawl does it, or the release can't say.
   */
  backfillExecutor(nsid: string): Promise<string | null>;
  /** Who backfills a collection, and what that executor says about it now (GET /admin/backfill/collections/{nsid}). */
  backfillCollection(nsid: string): Promise<BackfillCollection>;
  /** What a backfill couldn't fetch, by kind (GET /admin/backfill/{id}/errors): exact counts, and which a retry takes. */
  backfillFailures(id: string): Promise<BackfillFailures>;
  /** One kind of a backfill's failures, account by account, a page at a time. */
  backfillErrors(id: string, query: { kind: string; cursor?: string; limit?: number }): Promise<BackfillErrorPage>;
  /** Start a new backfill for a finished one's retryable failures (POST /admin/backfill/{id}/retry-failed). Answers the new job's id. */
  retryBackfillFailures(id: string, kinds?: string[]): Promise<{ id: string }>;
  /** The accounts a backfill found, or the ones it fetched, a page at a time (GET /admin/backfill/{id}/repos). */
  backfillRepos(id: string, query: { phase: "discovered" | "fetched"; cursor?: string; limit?: number }): Promise<BackfillRepoPage>;
  /** A backfill's accounts by data server (GET /admin/backfill/{id}/pds-summary). */
  backfillPdsSummary(id: string): Promise<PdsSummary[]>;
  /** Delete a finished backfill's per-account detail. The backfill stays listed. */
  clearBackfillDetails(id: string): Promise<void>;
  /** Delete the per-account detail of every finished backfill. */
  clearAllBackfillDetails(): Promise<void>;
  /** Recurring job schedules (GET /admin/job-schedules); none on a release without them. */
  listJobSchedules(): Promise<JobSchedule[]>;
  getJobSchedule(id: string): Promise<JobSchedule>;
  /** Stop queuing runs until resumed. */
  pauseJobSchedule(id: string): Promise<JobSchedule>;
  /** Queue runs again, from the next time it comes due. */
  resumeJobSchedule(id: string): Promise<JobSchedule>;
  /** Delete a schedule saved through the API. Jobs it already queued keep running. */
  deleteJobSchedule(id: string): Promise<void>;
  listJobs(query?: JobQuery): Promise<JobPage>;
  getJob(id: string): Promise<Job>;
  /** Ask a job to stop: at once if it hasn't started, at its next check if it has. */
  cancelJob(id: string): Promise<void>;
  pauseJob(id: string): Promise<void>;
  resumeJob(id: string): Promise<void>;
  /** What the job's script logged, oldest first. `after` is a line's id: only lines after it come back. */
  getJobLogs(id: string, query?: { after?: string; limit?: number }): Promise<JobLogPage>;

  listEvents(query?: EventQuery): Promise<EventPage>;
  /** The reads made under a space access grant, oldest first. */
  listGrantReads(grantId: string, cursor?: string): Promise<EventPage>;
  /** How many event log entries a purge would delete (GET /admin/events/count): protected entries aren't counted. */
  countEvents(filter: EventPurgeFilter): Promise<number>;
  /** Delete the matching entries in a background job (POST /admin/events/purge). Answers the job's id. */
  purgeEvents(filter: EventPurgeFilter): Promise<{ jobId: string }>;

  listApiClients(): Promise<ApiClient[]>;
  listApiKeys(): Promise<AdminApiKey[]>;
  /**
   * A page of API clients, API keys or linked repos, searched, filtered and
   * sorted by the instance (HAP-623, happyview#612). A release before that
   * sends every row, unfiltered, with no cursor.
   */
  pageApiClients(query: ListPageQuery): Promise<ListPage<ApiClient>>;
  pageApiKeys(query: ListPageQuery): Promise<ListPage<AdminApiKey>>;
  pageLinkedRepos(query: ListPageQuery): Promise<ListPage<LinkedRepo>>;
  /** Every permission the instance knows, by category. */
  listPermissions(): Promise<Permission[]>;
  /** The permissions and the templates a new member can start from. */
  getPermissionCatalog(): Promise<{ permissions: Permission[]; templates: PermissionTemplate[] }>;
  /** Settings › Team: add an admin by DID, optionally from a template. */
  addTeamMember(did: string, template?: string): Promise<void>;
  /** Grant and revoke permissions (a PATCH). */
  updateTeamPermissions(id: string, change: { grant: string[]; revoke: string[] }): Promise<void>;
  removeTeamMember(id: string): Promise<void>;
  /** Makes another member the owner; the caller stops being it. Only the owner can. */
  transferOwnership(id: string): Promise<void>;
  getXrpcProxy(): Promise<XrpcProxy>;
  /** A PUT. The patterns are always sent; HappyView still clears them for the open and disabled modes until happyview#656. */
  setXrpcProxy(proxy: XrpcProxy): Promise<void>;

  listScriptVariables(): Promise<ScriptVariable[]>;
  listDeadLetters(query?: DeadLetterQuery): Promise<DeadLetterPage>;
  /** How many are unresolved (GET /admin/dead-letters/count). */
  countDeadLetters(): Promise<number>;
  /** One with the record it failed on (GET /admin/dead-letters/{id}). */
  getDeadLetter(id: string): Promise<DeadLetterDetail>;
  /** Run the dead letter's event through its script again. */
  retryDeadLetter(id: string): Promise<void>;
  /** Fetch its record from the data server and index it again. */
  reindexDeadLetter(id: string): Promise<void>;
  /** Mark it resolved without running it. */
  dismissDeadLetter(id: string): Promise<void>;
  /** Retry, re-index, or dismiss many at once (POST /admin/dead-letters/bulk/{action}). */
  bulkDeadLetters(action: "retry" | "reindex" | "dismiss", target: DeadLetterTarget): Promise<BulkOutcome>;
  /** `enabled` is false while recording is off; what was held stays readable. */
  listScriptMetrics(window: MetricsWindow): Promise<{ enabled: boolean; scripts: ScriptMetric[] }>;
  /** One script's runs over a window, a point per step; null when it hasn't run in it. */
  getScriptSeries(trigger: string, window: MetricsWindow, step: MetricsStep): Promise<ScriptSeries | null>;

  listTeam(): Promise<TeamMember[]>;
  /** The signed-in caller and what it may do; null from a release without GET /admin/me. */
  getCaller(): Promise<Caller | null>;
  /**
   * A plan limit this instance has refused something over during this
   * session, by name (`seats`, `api_clients`, `log_retention_days`). The
   * instance names its limits only when it refuses, so this is what's known.
   */
  knownPlanLimit(limit: string): PlanLimit | undefined;
  /**
   * The dashboard's edits to the deployed project since its last deploy
   * (HAP-548), newest first. Null where there's nothing to report: no project
   * deployed, one served from the instance's disk, or a release before HAP-548.
   */
  listProjectEdits(): Promise<ProjectEdit[] | null>;
  listLabelers(): Promise<Labeler[]>;
  /** Installed plugins, and whether the instance can store their secrets. */
  listPlugins(): Promise<{ plugins: InstalledPlugin[]; encryptionConfigured: boolean }>;
  /** The plugin registry the instance follows, as it caches it. */
  listPluginCatalogue(): Promise<CataloguePlugin[]>;
  /** What installing would bring: its version, capabilities and secrets. */
  previewPlugin(origin: PluginOrigin): Promise<PluginPreview>;
  /** Install, accepting what its preview showed, and refused if the plugin changed since `previewDigest` was read. */
  installPlugin(origin: PluginOrigin, accepted: Acceptance, previewDigest?: string | null): Promise<InstalledPlugin>;
  /**
   * Update, switch channel, or reload. `registry` picks another version of a
   * registry plugin; without it, the plugin is reloaded as it is.
   */
  reloadPlugin(id: string, input?: { registry?: { channel?: string; version?: string; expectedVersion?: string }; accepted?: Acceptance; previewDigest?: string | null }): Promise<InstalledPlugin>;
  checkPluginUpdate(id: string): Promise<InstalledPlugin>;
  /**
   * Remove. Refused while plugins depend on it (code `HasDependents`) unless
   * `force`, which removes those too, and until `lexicons` says what becomes of
   * every lexicon they installed (code `LexiconsUndecided`, one issue each).
   */
  removePlugin(id: string, options?: { force?: boolean; lexicons?: Record<string, LexiconDisposal> }): Promise<{ removed: string[] }>;
  /** Keep or remove lexicons a plugin installed and no longer ships. Any left out stay waiting. */
  releaseDroppedLexicons(id: string, lexicons: Record<string, LexiconDisposal>): Promise<void>;
  /** The settings its manifest declares and what the operator set. A release without them answers none. */
  getPluginSettings(id: string): Promise<PluginSettings>;
  /** A PUT of every value; a key left out, or null, reads its default. */
  setPluginSettings(id: string, values: Record<string, unknown>): Promise<PluginSettings>;
  /** Secret keys with their values masked as ********. */
  getPluginSecrets(id: string): Promise<Record<string, string>>;
  /** A PUT: ******** keeps a stored value, "" clears it. */
  setPluginSecrets(id: string, secrets: Record<string, string>): Promise<void>;
  getPluginAllowedHosts(id: string): Promise<string[]>;
  setPluginAllowedHosts(id: string, hosts: string[]): Promise<void>;
  listPublishingRules(): Promise<PublishingRule[]>;

  listSpaces(query?: { cursor?: string; limit?: number }): Promise<SpacePage>;
  getSpace(id: string): Promise<SpaceDetail>;
  /** A space DID's rotation keys, document and the operations the instance signed for it. */
  getSpaceIdentity(id: string): Promise<SpaceIdentity>;
  /** Where a space is hosted, and its newest move to another PDS. */
  getSpaceHandoff(id: string): Promise<SpaceHandoffStatus>;
  /** Signing for a space's DID. Refused everywhere unless the `spaceIdentity` capability is on. */
  spaceIdentity: SpaceIdentityActions;
  /** Spaces in a policy shape that no longer exists. */
  listRetiredSpaces(): Promise<RetiredSpaces>;
  /** Give a retired space a policy; `managingApp` picks one when its rules name two. */
  convertSpace(id: string, to: SpaceConversion, managingApp?: string): Promise<{ droppedAllowedApps: string[] | null }>;
  getInspector(): Promise<InspectorStatus>;
  /** The viewer's live grant that covers a space's records, if any. */
  getSpaceAccess(id: string): Promise<AccessGrant | null>;
  /** The viewer's live grant that covers an account's records, if any. */
  getAccountAccess(did: string): Promise<AccessGrant | null>;
  /** Logged with its reason, as is every read made under it. */
  requestAccess(input: { scope: GrantScope; target: string; reason: string; minutes: number }): Promise<AccessGrant>;
  endAccess(grantId: string): Promise<void>;
  /** Refused with `SpaceAccessGrantRequired` without a grant. Each page read is logged. */
  listSpaceRecords(id: string, query?: { collection?: string; repo?: string; cursor?: string; limit?: number }): Promise<SpaceRecordPage>;
  /** A blob a record in the space references. Each read is logged. */
  spaceBlob(id: string, cid: string): Promise<Blob>;
  listAccountSpaces(did: string): Promise<AccountSpace[]>;
  listAccountSpaceRecords(did: string, query?: { cursor?: string; limit?: number }): Promise<SpaceRecordPage<AccountSpaceRecord>>;

  /** Null when the instance has no service identity set up. */
  getServiceIdentity(): Promise<ServiceIdentity | null>;
  /** Changing the service identity's mode, step by step, as HappyView's setup wizard does it. */
  identitySetup: IdentitySetup;
  listServiceEntries(): Promise<ServiceEntry[]>;
  /**
   * Publish the service entries to the DID document (POST
   * /admin/service-entries/sync-plc…): a did:plc signs it with its rotation
   * key; an attached account signs it with a code it's emailed. Entries
   * removed here are removed there.
   */
  syncPlc(): Promise<void>;
  requestSyncCode(): Promise<void>;
  submitSyncCode(token: string): Promise<void>;
  /**
   * A handle or DID resolved by the instance (GET /admin/identity/resolve):
   * the DID, and its handle when it names the DID back. The browser itself
   * never asks a PDS, PLC or did:web host (review, Dec 2). With `profile`,
   * the display name from the account's profile record too.
   */
  resolveIdentity(identifier: string, options?: { profile?: boolean }): Promise<{ did: string; handle: string | null; displayName?: string }>;
  /** Add a service to the DID document (POST /admin/service-entries). */
  createServiceEntry(input: { fragment: string; type: string }): Promise<void>;
  /** Remove one (DELETE /admin/service-entries/{id}). */
  deleteServiceEntry(id: string): Promise<void>;
  /**
   * A service entry's XRPC access (Trezy, Dec 3: as HappyView's own page has
   * it): every XRPC, or only the lexicons bound to it.
   */
  serviceEntryXrpcs(id: string): Promise<string[]>;
  setServiceEntryAccess(id: string, access: "all" | "specific"): Promise<void>;
  bindServiceEntryXrpcs(id: string, add: string[], remove: string[]): Promise<void>;
  listVerificationMethods(): Promise<VerificationMethod[]>;
  /**
   * Add a key to the DID document (POST /admin/verification-methods): the
   * instance makes a P-256 key and keeps its private half. `name` is the
   * fragment without its #.
   */
  createVerificationMethod(name: string): Promise<VerificationMethod>;
  /** Remove one (DELETE /admin/verification-methods/{name}). */
  deleteVerificationMethod(name: string): Promise<void>;

  /** Ingest by collection and action. `enabled` false: the instance has script metrics off, so the rows are incomplete (a stored window keeps only what was recorded before), never "nothing happened". */
  listIngestMetrics(window: MetricsWindow): Promise<{ enabled: boolean; rows: IngestMetric[] }>;
  getTotals(): Promise<Totals>;
  /** XRPC requests by method kind (query, procedure, other), per hour or day; null on a release without the counter (before 3.0.0-beta.33). */
  getRequestSeries(query: SeriesQuery): Promise<Series | null>;
  /** Records handed to ingest by origin (live, backfill, store_pass, retry, unknown), per hour or day; null on a release without the counter. */
  getDeliveredSeries(query: SeriesQuery): Promise<Series | null>;

  /** Set a script variable. Its value is never read back. */
  setScriptVariable(key: string, value: string): Promise<void>;
  deleteScriptVariable(key: string): Promise<void>;
  /** Create an API key. The whole key is in this answer only; keep it nowhere. */
  createApiKey(name: string, permissions: string[]): Promise<{ key: AdminApiKey; secret: string }>;
  revokeApiKey(id: string): Promise<void>;
  addLabeler(did: string): Promise<void>;
  setLabelerPaused(did: string, paused: boolean): Promise<void>;
  removeLabeler(did: string): Promise<void>;

  /** The languages an installed interpreter runs (GET /admin/scripts/languages). */
  listScriptLanguages(): Promise<string[]>;
  /**
   * The declarations a language's interpreter renders for editors, for every library and lexicon on
   * the instance (GET /admin/editor/declarations, since HappyView 3.0.0-alpha.34). The script editor
   * completes from them; a 404 means no interpreter claims the language, or a release without the route.
   */
  getEditorDeclarations(language: string): Promise<DeclarationFile[]>;
  /** Create or replace a script by its id (POST /admin/scripts, an upsert). */
  saveScript(input: ScriptInput): Promise<void>;
  /** Change only the named fields (PATCH /admin/scripts/{id}), so an unchanged body is never rechecked. */
  updateScript(id: string, patch: ScriptPatch): Promise<void>;
  deleteScript(id: string): Promise<void>;
  /**
   * Start a backfill job; without a collection it backfills every one. A
   * source picks replay or crawl over the instance's default; a relay cursor
   * continues a crawl's listing of the collection from where it stopped.
   */
  startBackfill(input: { collection?: string; dids?: string[]; source?: BackfillSource; relayCursor?: string }): Promise<{ jobId: string }>;
  /** Register an app. A confidential client's secret is in this answer only. */
  createApiClient(input: ApiClientInput): Promise<{ client: ApiClient; secret: string | null }>;
  deleteApiClient(id: string): Promise<void>;
  /** The instance's default client rate limit (public GET /config), or null where it doesn't say. */
  getRateLimitDefaults(): Promise<{ capacity: number; refill: number } | null>;
  /** Which optional parts the instance has on (public GET /config `features`), and whether a hosting platform manages it; anything it doesn't say is undefined. */
  getFeatures(options?: { fresh?: boolean }): Promise<{ spaces?: boolean; spaceInspector?: boolean; platformManaged?: boolean }>;
  /** About the instance (public GET /config). */
  getInstanceInfo(): Promise<InstanceInfo>;
  /** What HappyView's update check knows (GET /admin/update-status). */
  getUpdateStatus(): Promise<UpdateStatus>;
  /** Whether ingest is held off (GET /admin/ingest, stats:read). */
  getIngestStatus(): Promise<IngestStatus>;
  /** HappyView's opt-in telemetry (/admin/settings/telemetry): settings:manage only. */
  telemetry: TelemetryApi;
  /** Change a client's name, home, redirects, scopes or rate limit (a PUT). */
  updateApiClient(id: string, patch: ApiClientPatch): Promise<void>;
  /** Disable or re-enable a client without deleting it (a PUT). */
  setApiClientActive(id: string, active: boolean): Promise<void>;
  /** Whether a client's users must consent before it reaches HappyView-held spaces (a PUT). */
  setApiClientSpaceConsent(id: string, required: boolean): Promise<void>;

  /** A confidential client's secrets, revoked ones too. */
  listClientSecrets(clientId: string): Promise<ClientSecret[]>;
  /** Add a secret beside the others; they all keep working. Its value is in this answer only. */
  addClientSecret(clientId: string, label: string): Promise<AddedClientSecret>;
  /** Refuse a secret from its next request. */
  revokeClientSecret(clientId: string, secretId: string): Promise<RevokedClientSecret>;
  /** The keys HappyView signs a client's AT Protocol client assertions with. */
  listClientSigningKeys(clientId: string): Promise<ClientSigningKeys>;
  /** Make the client's first signing key; answers the current one if it has one. */
  generateClientSigningKey(clientId: string): Promise<{ kid: string; jwksUri: string }>;
  rotateClientSigningKey(clientId: string, takeover: KeyTakeover): Promise<KeyRotation>;
  /** Unpublish a retiring or pending key and end the sessions pinned to it. */
  revokeClientSigningKey(clientId: string, kid: string): Promise<{ sessionsDestroyed: number }>;
  /** Unpublish every key, the current one too: the client stops being confidential. */
  removeClientSigningKeys(clientId: string): Promise<{ removed: number; sessionsDestroyed: number }>;
  /** Read the client's published metadata again (HappyView caches it for a minute). */
  checkClientConfidentiality(clientId: string): Promise<ConfidentialityCheck>;

  /** Lexicon Publishing: where rules can publish to. */
  listPublishTargets(): Promise<PublishTarget[]>;
  /** Records still published for lexicons the instance no longer has. Only unpublishing removes them. */
  listOrphanedPublications(): Promise<OrphanedPublication[]>;
  /** Delete a lexicon's published record, and keep it out of auto-publish until it's published by hand. */
  unpublishLexicon(nsid: string): Promise<void>;
  /** A new rule (POST). Its pattern can't change afterwards; auto-publish defaults off, as the API's does. */
  createPublishingRule(input: RuleInput & { pattern: string }): Promise<void>;
  /** Change a rule's destination or auto-publish (a PATCH). */
  updatePublishingRule(id: string, input: Partial<RuleInput>): Promise<void>;
  deletePublishingRule(id: string): Promise<void>;

  /** Service Identity › OAuth keys. */
  listOAuthKeys(): Promise<OAuthKey[]>;
  /** Publish a new key (pending ~75 minutes), or switch at once with `immediate`. */
  rotateOAuthKey(immediate: boolean): Promise<KeyRotation>;
  /** Unpublish a key and end every session pinned to it. The current key is refused. */
  revokeOAuthKey(kid: string): Promise<{ sessionsDestroyed: number }>;

  /** Service Identity › Instance domains. */
  listDomains(): Promise<InstanceDomain[]>;
  addDomain(url: string): Promise<InstanceDomain>;
  removeDomain(id: string): Promise<void>;
  setPrimaryDomain(id: string): Promise<void>;

  /** Linked Repos. */
  listLinkedRepos(): Promise<LinkedRepo[]>;
  createLinkedRepo(input: { handle?: string; reason?: string; scopes: string }): Promise<LinkedRepo>;
  /** The URL to send a browser to, to authorize a grant that names an account. */
  authorizeLinkedRepo(id: string): Promise<string>;
  /** A single-use invite. Its URL is in this answer only. */
  mintLinkedRepoInvite(id: string, expiresInSecs?: number): Promise<{ url: string; expiresAt: string }>;
  listLinkedRepoInvites(id: string): Promise<LinkedRepoInvite[]>;
  revokeLinkedRepoInvite(id: string, inviteId: string): Promise<void>;
  deleteLinkedRepo(id: string): Promise<void>;

  /** Settings › General. */
  listSettings(): Promise<InstanceSetting[]>;
  /** A PUT, so it waits on the release that allows one (`patchRequests`). */
  setSetting(key: string, value: string): Promise<void>;
  /** Remove the stored value, so the environment's (or the default) applies. */
  deleteSetting(key: string): Promise<void>;
  getDbInfo(): Promise<DbInfo>;
  getCallerBudgets(): Promise<CallerBudgets>;
  /** Store an image of up to 5 MB as the instance's logo (PUT /admin/settings/logo). It shows in place of `logo_uri`. */
  uploadLogo(file: Blob): Promise<void>;
  removeLogo(): Promise<void>;
  listFeatureFlags(): Promise<FeatureFlag[]>;
  /** Turn a feature flag on or off (PUT /admin/feature-flags/{key}, or its setting on older releases). */
  setFeatureFlag(key: string, enabled: boolean): Promise<void>;

  /** Observability › Database, Record compression, Jetstream. */
  getDatabaseStatus(): Promise<DatabaseStatus>;
  /** Arm or disarm the one-time vacuum at the next restart (SQLite only). */
  scheduleVacuum(scheduled: boolean): Promise<void>;
  /** Train a new zstd dictionary for one collection (SQLite only). */
  retrainCompression(collection: string): Promise<{ dictId: number }>;
  getJetstreamStatus(): Promise<JetstreamStatus>;
}

/** Fired on window after a feature flag changes, so the host rereads what's switched on (the sidebar). */
export const FEATURES_CHANGED = "hv:features-changed";

export type AdminCapabilities = {
  /** Records can be filtered by DID, handle or AT URI. */
  recordSearch: boolean;
  /** Publishing rules can be changed (auto-publish). */
  ruleEdits: boolean;
  /** Rate limiting can be turned off per lexicon. */
  rateLimitToggle: boolean;
  /** PUT and PATCH requests get through (HappyView's CORS allows them). Pausing a labeler needs it. */
  patchRequests: boolean;
  /** Domains can be added, removed and made primary here. False where a hosting platform manages them. */
  domainWrites: boolean;
  /** The owner can hand ownership to another member. False where a hosting platform's account is the owner. */
  ownerTransfer: boolean;
  /** API clients carry `require_space_consent` (happyview#547). */
  spaceConsent: boolean;
  /** An API client's rate limit can be turned off (`rate_limit_enabled`, happyview#582). */
  rateLimitOff: boolean;
  /**
   * The service identity's mode can be changed here: the instance answers
   * the setup steps to a management ticket (a HappyView release after
   * HAP-6xx; until then, HappyView's own /setup wizard does it).
   */
  identityModes: boolean;
  /** A space DID's rotation keys and PLC operations can be changed here. */
  spaceIdentity: boolean;
};

/** Why the space identity actions are missing where the `spaceIdentity` capability is off. */
export const SPACE_IDENTITY_UNAVAILABLE = "Space identity management isn't available in this deployment.";

/**
 * Each action needs the space's DID typed back as `confirmDid`, and a
 * sign-in made for it moments before: without one the instance refuses
 * with the code `ReauthRequired`, and {@link SpaceIdentityActions.reauthSignIn}
 * says where to sign in.
 */
export type SpaceIdentityActions = {
  /** Add a rotation key; position 0 is the highest authority. */
  addRotationKey(spaceId: string, input: { key: string; position?: number; confirmDid: string }): Promise<SpaceIdentityChange>;
  /** What an operation would change, without signing it or needing a sign-in. */
  previewOperation(spaceId: string, changes: SpaceIdentityChanges): Promise<SpaceIdentityChange>;
  /** Sign and submit an operation. */
  submitOperation(
    spaceId: string,
    changes: SpaceIdentityChanges,
    confirm: { confirmDid: string; relinquish: boolean; acknowledgeWarnings: boolean },
  ): Promise<SpaceIdentityChange>;
  /** The instance's rotation key for the DID. Super admins only. */
  exportRotationKey(spaceId: string, confirmDid: string): Promise<ExportedRotationKey>;
  /** Hand the space's DID to another PDS. */
  startHandoff(spaceId: string, input: HandoffInput): Promise<{ id: string }>;
  cancelHandoff(spaceId: string, handoffId: string, confirmDid: string): Promise<void>;
  /** Host a space here again after it was handed off. */
  undelegate(spaceId: string, confirmDid: string): Promise<void>;
  /** A creator's move, before its import is sent. */
  cancelMove(spaceId: string, confirmDid: string): Promise<void>;
  /** A held move: take the repo already on the creator's PDS as it is. */
  finishMove(spaceId: string, confirmDid: string): Promise<void>;
  /** A move that hasn't switched: delete the copy it made and host the space here again. */
  abandonMove(spaceId: string, confirmDid: string): Promise<void>;
  /**
   * A held move: host the space here again once the creator's PDS has no
   * space at its address. Refused with the code `CopyRemains` while one
   * may be there; `checked` is the admin's note of what they checked, for
   * when only an anonymous check can be made.
   */
  releaseMove(spaceId: string, confirmDid: string, checked?: string): Promise<void>;
  /** Change who may use a hand-off tool. Super admins only. */
  setHandoffSetting(key: HandoffSettingKey, value: HandoffSettingValue): Promise<void>;
  /** Where to sign in again to confirm `action` (such as `rotation-keys:<space id>`), coming back to `returnTo`. */
  reauthSignIn(action: string, returnTo: string): Promise<string>;
};

/** Who may use each hand-off tool: admins (`admin`) or, for creators' own tools, creators (`on`). Unset is `off`. */
export const HANDOFF_SETTINGS = {
  "space_handoff.rotation_keys": "admin",
  "space_handoff.plc_operations": "admin",
  "space_handoff.key_export": "admin",
  "space_handoff.migrate": "admin",
  "space_handoff.legacy_migrate": "on",
  "space_handoff.owner_rotation_keys": "on",
} as const;
export type HandoffSettingKey = keyof typeof HANDOFF_SETTINGS;
export type HandoffSettingValue = "off" | (typeof HANDOFF_SETTINGS)[HandoffSettingKey];

export type HandoffInput = {
  targetPds: string;
  inviteCode?: string;
  confirmDid: string;
  /** Members can write only from a PDS that supports spaces once it's moved. */
  confirmNewMembersNeedSpacesPds: boolean;
  /** The space's published member list is withdrawn. */
  confirmDropPublishedMembers: boolean;
};

/** A lexicon as its authority publishes it, before it's added. */
export type ResolvedNetworkLexicon = {
  nsid: string;
  authorityDid: string;
  type: LexiconType | undefined;
  json: unknown;
  /** Already on this instance, from any source: adding would replace it. */
  exists: boolean;
};

export type AddedNetworkLexicon = { nsid: string; authorityDid: string; revision: number; backfillJobId: string | null };

export type AdminErrorKind =
  /** No credentials, or they expired. */
  | "unauthorized"
  /** Signed in, but not an admin of this instance, or missing the permission. */
  | "forbidden"
  | "not-found"
  /** The request was refused as malformed; `issues` says where. */
  | "invalid"
  /** The instance could not be reached. */
  | "network"
  /** The instance can't be managed from here right now (an old release, say). */
  | "unavailable"
  | "server";

/** Where the instance points someone whose plan is in the way: its own URL and label. */
export type PlanAction = { url: string; label: string };

/** A plan limit the instance refused a change over (HappyView's LimitReached). */
export type PlanLimit = { limit: string; max?: number; current?: number; action?: PlanAction };

export class AdminApiError extends Error {
  readonly kind: AdminErrorKind;
  readonly issues: ValidationIssue[];
  readonly status?: number;
  /** A heading the host chose for this refusal, in place of the kind's own. */
  readonly title?: string;
  /** The instance's error code, where it gave one beside its message (e.g. `FeatureDisabled`). */
  readonly code?: string;
  /** Set when a plan limit refused the change. */
  readonly planLimit?: PlanLimit;
  /** The removed v2 globals a refused script still reads, which the Migrate dialog can rewrite. */
  readonly removedGlobals?: string[];

  constructor(
    kind: AdminErrorKind,
    message: string,
    options: { issues?: ValidationIssue[]; status?: number; title?: string; code?: string; planLimit?: PlanLimit; removedGlobals?: string[] } = {},
  ) {
    super(message);
    this.name = "AdminApiError";
    this.kind = kind;
    this.issues = options.issues ?? [];
    this.status = options.status;
    this.title = options.title;
    this.code = options.code;
    this.planLimit = options.planLimit;
    this.removedGlobals = options.removedGlobals;
  }
}

export function errorKind(cause: unknown): AdminErrorKind {
  return cause instanceof AdminApiError ? cause.kind : "server";
}

export function kindForStatus(status: number): AdminErrorKind {
  if (status === 401) return "unauthorized";
  if (status === 403) return "forbidden";
  if (status === 404) return "not-found";
  if (status === 400 || status === 409 || status === 422) return "invalid";
  return "server";
}

/** GET /admin/lexicons's query (happyview#610). Every field is optional; values outside these are a 400. */
export type LexiconQuery = {
  q?: string;
  type?: "record" | "query" | "procedure" | "space" | "definitions";
  layer?: "project" | "manual" | "network" | "plugin";
  sort?: "id" | "type" | "layer" | "created_at" | "updated_at" | "record_count";
  dir?: "asc" | "desc";
  limit?: number;
  cursor?: string;
};

/** The query string for a LexiconQuery, `counts` included when asked for. */
export function lexiconQueryString(query: LexiconQuery, counts: boolean): string {
  const params = new URLSearchParams();
  const q = query.q?.trim();
  if (q) params.set("q", q);
  if (query.type) params.set("type", query.type);
  if (query.layer) params.set("layer", query.layer);
  if (query.sort) params.set("sort", query.sort);
  if (query.dir) params.set("dir", query.dir);
  if (counts) params.set("counts", "true");
  if (query.limit !== undefined) params.set("limit", String(query.limit));
  if (query.cursor) params.set("cursor", query.cursor);
  const text = params.toString();
  return text ? `?${text}` : "";
}

/**
 * A list route's query (happyview#612): search, filters by their wire names
 * (`client_type`, `revoked`, `status`…), sort and direction, and a page.
 */
export type ListPageQuery = { q?: string; filters?: Record<string, string | undefined>; sort?: string; dir?: "asc" | "desc"; limit?: number; cursor?: string };
export type ListPage<T> = { items: T[]; cursor: string | null };

export function listQueryString(query: ListPageQuery): string {
  const params = new URLSearchParams();
  const q = query.q?.trim();
  if (q) params.set("q", q);
  for (const [key, value] of Object.entries(query.filters ?? {})) if (value) params.set(key, value);
  if (query.sort) params.set("sort", query.sort);
  if (query.dir) params.set("dir", query.dir);
  if (query.limit !== undefined) params.set("limit", String(query.limit));
  if (query.cursor) params.set("cursor", query.cursor);
  const text = params.toString();
  return text ? `?${text}` : "";
}

/** The modes a service identity can be in (HappyView's service_identity.mode). */
export type TelemetryApi = {
  get(): Promise<TelemetrySettings>;
  update(change: TelemetryChange): Promise<TelemetrySettings>;
  /** Records that the question was answered, leaving the answer as it is. */
  dismiss(): Promise<TelemetrySettings>;
  /** Exactly what a report would send now. */
  preview(): Promise<unknown>;
  /** Sends a report; the comparison's cohort size, when the collector has one. */
  send(): Promise<{ cohortSize: number | null }>;
};

export type IdentityMode = "did_web" | "did_plc" | "attach_account" | "not_exposed";

/** Where an identity change stands (HappyView's setup status). */
export type IdentitySetupStatus = {
  mode: IdentityMode | null;
  configured: boolean;
  plcVerified: boolean;
  complete: boolean;
  /** An attached account's progress, so a reload picks up where it was: signed in as it, and its code sent. */
  attach?: { signedIn: boolean; codeRequested: boolean };
  /** The modes the instance allows, and why one isn't (Trezy: did:web only on the instance's primary HappyProto domain). Absent: all. */
  allowed?: Partial<Record<IdentityMode, { ok: boolean; reason?: string }>>;
  /**
   * The domains a did:web can use, the primary first, and the one it uses
   * (hv#623). `chosen` is null unless the identity is a did:web with a
   * chosen domain: a did:web from before that follows whichever domain a
   * request came in on. Absent before the release that has it.
   */
  didWeb?: { hosts: { host: string; primary: boolean }[]; chosen: string | null };
};

/** Whether a domain really reaches the instance, so a did:web can use it (hv#623's check, up to ~5s). */
export type DidWebHostCheck = { ok: true } | { ok: false; reason: string };

/**
 * The steps of an identity change, in HappyView's order: reset, choose a
 * mode (the instance makes the keys), then the mode's own steps, then
 * complete. Every step needs settings:manage.
 */
export type IdentitySetup = {
  status(): Promise<IdentitySetupStatus>;
  /**
   * Change to a mode in one step (review, Dec 3): the instance checks it
   * first (the did:web domain rule, the account), and only then starts
   * over (keys and a did:plc dropped, service entries kept, setup not
   * complete) and generates what the mode needs. A refusal changes nothing.
   */
  changeMode(mode: IdentityMode, attachedAccountDid?: string, guard?: { expectedMode?: IdentityMode; confirmDid?: string; didWebHost?: string }): Promise<void>;
  /** did:web: whether `host` is one of the instance's domains and really reaches it (hv#623). */
  checkDidWebHost(host: string): Promise<DidWebHostCheck>;
  /** did:plc: register the DID with the PLC directory; answers the DID this setup registered if it already did. */
  registerPlc(): Promise<{ did: string }>;
  /** did:plc: the rotation key, exported once, before setup completes. */
  rotationKey(): Promise<Blob>;
  /** did:web: the DID document the instance serves. */
  didDocument(): Promise<unknown>;
  /**
   * did:web: what the instance's own address answers at /.well-known/did.json,
   * the document resolvers fetch (MARVIN, Dec 3: the setup checks it's reachable).
   */
  publishedDidDocument(): Promise<unknown>;
  /**
   * Attach: where to sign in as the account, returning to `returnTo` with
   * `attach_state`, and that state, which this tab must see come back (the
   * instance binds it to this admin and accepts it once). `reauth`: after
   * setup, when the account's session has expired.
   */
  attachSignIn(handleOrDid: string, returnTo: string, options?: { reauth?: boolean }): Promise<{ url: string; state: string }>;
  /** Attach: after the sign-in, keep the account's session for the instance. */
  attachConfirm(state: string): Promise<void>;
  /** Attach: email the account a code to sign the PLC change. */
  requestPlcToken(): Promise<void>;
  /** Attach: sign and submit the PLC change with the emailed code. */
  submitPlcToken(token: string): Promise<void>;
  /** Attach: whether the account's DID document lists this instance yet. */
  checkPlc(): Promise<boolean>;
  complete(): Promise<void>;
};

/** A backfill's failures by kind, as HappyView counts them. Past `cap` failures, only counts are kept. */
export type BackfillFailures = { counts: { kind: string; count: number; retryable: boolean }[]; capped?: boolean; cap?: number };

export type BackfillError = { did: string; collection: string | null; message: string; attempts: number; lastAt: string };
export type BackfillErrorPage = { errors: BackfillError[]; cursor: string | null };

export type BackfillRepo = { did: string; pdsEndpoint: string | null; recordsFetched: number };
export type BackfillRepoPage = { repos: BackfillRepo[]; cursor: string | null };

export type PdsSummary = { pdsEndpoint: string; totalRepos: number; completedRepos: number; totalRecords: number; rateLimited: number };

/** What an executor says about a collection it backfills, such as the network store's crawl of it. */
export type CollectionSummary = { message: string; records: number | null; state: "queued" | "running" | "complete" | "failed" | null; retryAt: string | null };
export type BackfillCollection = { executor: string | null; summary: CollectionSummary | null };

/** The sources a backfill may ask for; with none, the instance's default decides. */
export type BackfillSource = "replay" | "crawl";
