import type { AccessGrant, AccountSpaceRecord, Series, SeriesQuery, Space, SpaceRecord, SpaceRule } from "./types";
import { AdminApiError, HANDOFF_SETTINGS, type AdminApi, type BackfillCollection, type BackfillFailures, type SpaceIdentityActions, type IdentityMode, type ListPage, type ListPageQuery, type PlanLimit } from "./api";
import { installedLexicons, type CataloguePlugin, type InstalledPlugin, type PluginPreview, type PluginSettings } from "./plugins";
import { handlerSlots, scriptId, splitScriptId } from "./handlers";
import { nsidAuthority, parseAtUri } from "./nsid";
import type {
  VerificationMethod,
  SpaceHandoff,
  SpaceHandoffStatus,
  SpaceIdentity,
  SpaceIdentityChange,
  SpaceIdentityChanges,
  InstanceDomain,
  InstanceSetting,
  LinkedRepo,
  LinkedRepoInvite,
  OAuthKey,
  ClientSecret,
  AdminApiKey,
  BulkOutcome,
  DeadLetterDetail,
  ScriptMetric,
  ApiClient,
  BackfillInfo,
  EventPage,
  HookStats,
  Job,
  JobLog,
  JobSchedule,
  JobPage,
  LogEvent,
  EventPurgeFilter,
  OrphanedPublication,
  IndexedRecord,
  LexiconDetail,
  LexiconSettings,
  LexiconSettingsPatch,
  LexiconSource,
  LexiconSummary,
  LexiconType,
  Publication,
  RecordPage,
  RecordQuery,
  Resolution,
  SaveResult,
  ScriptDetail,
  ScriptInput,
  ScriptStats,
  CodemodResult,
  MetricsStep,
  MetricsWindow,
  ScriptSeries,
  ScriptSummary,
  ServiceEntry,
  ValidationIssue,
  ProjectEdit,
  ServiceIdentity,
  TelemetrySettings,
} from "./types";
import { filtersRecords, jobMatches, recordMatches } from "./types";
import { isNsid, validateLexicon } from "./validate";

/**
 * A fixtures adapter: an in-memory HappyView instance with realistic data,
 * so the screens run before the admin-API auth question is settled.
 *
 * It keeps its own state, so saving settings, removing a service or
 * deleting a record behaves as it would against an instance until reload.
 *
 * `mode` puts every read into one of the screens' other states, so each can
 * be seen on demand: `empty`, `error` (the instance can't be reached),
 * `forbidden` (signed in, not an admin) and `slow` (a long load).
 */

export type FixtureMode = "normal" | "empty" | "error" | "forbidden" | "slow";

export const FIXTURE_MODES: FixtureMode[] = ["normal", "empty", "error", "forbidden", "slow"];

const NS = "games.gamesgamesgamesgames";
const HAPPYPROTO = { did: "did:plc:mo7vq4jbioxwafy5zkcc3eux", handle: "happyproto.at" };

/** Display names the instance would read from profile records. */
const FIXTURE_DISPLAY_NAMES: Record<string, string> = {
  [HAPPYPROTO.did]: "HappyProto",
  "did:plc:fxdanaaaaaaaaaaaaaaaaaaa": "Dana Reyes",
};

/** The retention settings a plan caps, as HappyView names them. */
const RETENTION_CEILED = ["event_log_retention_days", "backfill_retention_days"];
/** The fixture project's plan limits: a Small plan, as test4 has. */
const SMALL_PLAN = {
  log_retention_days: { limit: "log_retention_days", max: 3, action: { url: "https://happyproto.at/pricing", label: "Upgrade plan" } },
} satisfies Record<string, PlanLimit & { max: number }>;
/** Fixture times are relative to when the adapter module loads, so "3 hours ago" stays true. */
const NOW = Math.floor(Date.now() / 60_000) * 60_000;
const ago = (ms: number) => new Date(NOW - ms).toISOString();
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** A plugin installed from a URL whose manifest has since grown: reloading it asks for consent. */
const RELAY_MANIFEST = "https://plugins.example.com/webhook-relay/manifest.json";
const relayManifest: PluginPreview = {
  id: "webhook-relay",
  name: "Webhook relay",
  version: "0.4.0",
  description: "Forward record events to a webhook.",
  type: "library",
  namespace: "relay",
  requiredSecrets: [],
  dependencies: [],
  allowedHosts: ["hooks.example.com", "*.hooks.example.net"],
  capabilities: {
    declared: [
      { name: "log", risk: "low", description: "Write to the event log." },
      { name: "network:request", risk: "medium", description: "Make HTTP requests to the hosts it lists." },
      { name: "records:read", risk: "medium", description: "Read records this instance indexes." },
    ],
    requiredByImports: [],
    undeclared: [],
  },
  lexicons: [],
  sha256: "ef".repeat(32),
  previewDigest: null,
};

/** A URL plugin with a lexicon it no longer ships, and declared settings. */
const SEARCH_MANIFEST = "https://plugins.example.com/search/manifest.json";
/** A URL plugin that didn't load: its manifest asks for more than was accepted. */
const MODQ_MANIFEST = "https://plugins.example.com/moderation-queue/manifest.json";
const modqManifest: PluginPreview = {
  id: "moderation-queue",
  name: "Moderation queue",
  version: "0.3.0",
  description: "Hold new posts for review.",
  type: "library",
  namespace: "modq",
  requiredSecrets: [],
  dependencies: [],
  allowedHosts: ["mod.example.com"],
  capabilities: {
    declared: [
      { name: "log", risk: "low", description: "Write to the event log." },
      { name: "network:request", risk: "medium", description: "Make HTTP requests to the hosts it lists." },
      { name: "record_scripts:named", risk: "high", description: "Run its own script on record events.", collections: ["app.bsky.feed.post"] },
    ],
    requiredByImports: [],
    undeclared: [],
  },
  lexicons: [{ id: "com.example.modq.decision", type: "record", status: "adds", indexes: true, backfills: false }],
  sha256: "78".repeat(32),
  previewDigest: null,
};
const manifests = new Map<string, PluginPreview>([
  [RELAY_MANIFEST, relayManifest],
  [MODQ_MANIFEST, modqManifest],
]);

type FixtureLexicon = {
  nsid: string;
  type: LexiconType;
  source: LexiconSource;
  json: Record<string, unknown>;
  recordCount?: number;
  createdAt?: string;
  updatedAt?: string;
  path?: string;
  revision?: number;
  settings: LexiconSettings;
  publication?: Publication;
  authorityDid: string | null;
  authorityHandle?: string;
  locked?: boolean;
  editedSinceDeploy?: { at: string; by: string } | null;
  plugin?: { id: string; droppedAt?: string };
  backfill?: boolean;
  lastFetchedAt?: string;
};

function recordDoc(nsid: string, description: string, properties: Record<string, unknown>, required: string[], key = "any") {
  return {
    lexicon: 1,
    id: nsid,
    defs: {
      main: {
        type: "record",
        description,
        key,
        record: { type: "object", required, properties },
      },
    },
  };
}

function queryDoc(nsid: string, description: string, parameters: Record<string, unknown>, output: Record<string, unknown>) {
  return {
    lexicon: 1,
    id: nsid,
    defs: {
      main: {
        type: "query",
        description,
        parameters: { type: "params", ...parameters },
        output: { encoding: "application/json", schema: output },
      },
    },
  };
}

/**
 * What "the network" publishes, for adding a network lexicon on fixtures:
 * a record, a query, and one already on the fixture instance.
 */
const BSKY = { did: "did:plc:4v4y5r3lwsbtmsxhile2ljac", handle: "bsky.app" };
const NETWORK_LEXICONS: Record<string, { authorityDid: string; authorityHandle?: string; json: Record<string, unknown> }> = {
  "app.bsky.feed.post": {
    authorityDid: BSKY.did,
    authorityHandle: BSKY.handle,
    json: recordDoc(
      "app.bsky.feed.post",
      "Record containing a Bluesky post.",
      { text: { type: "string", maxLength: 3000, maxGraphemes: 300 }, createdAt: { type: "string", format: "datetime" } },
      ["text", "createdAt"],
      "tid",
    ),
  },
  "app.bsky.feed.getTimeline": {
    authorityDid: BSKY.did,
    authorityHandle: BSKY.handle,
    json: queryDoc(
      "app.bsky.feed.getTimeline",
      "Get a view of the requesting account's home timeline.",
      { properties: { limit: { type: "integer", minimum: 1, maximum: 100, default: 50 }, cursor: { type: "string" } } },
      { type: "object", required: ["feed"], properties: { cursor: { type: "string" }, feed: { type: "array", items: { type: "unknown" } } } },
    ),
  },
  "app.bsky.actor.profile": {
    authorityDid: BSKY.did,
    authorityHandle: BSKY.handle,
    json: recordDoc("app.bsky.actor.profile", "A declaration of a Bluesky account profile.", { displayName: { type: "string" } }, [], "literal:self"),
  },
};

const GAME_PROPERTIES = {
  name: { type: "string", maxLength: 640, maxGraphemes: 64 },
  summary: { type: "string", description: "A short description of the game.", maxGraphemes: 3000 },
  description: {
    type: "string",
    description: "Detailed game description in plain text, with formatting expressed via descriptionFacets.",
  },
  descriptionFacets: {
    type: "array",
    description: "Rich text facets for the description field.",
    items: { type: "ref", ref: `${NS}.richtext.facet` },
  },
  ageRatings: { type: "array", items: { type: "ref", ref: `${NS}.defs#ageRating` } },
  alternativeNames: { type: "array", items: { type: "ref", ref: `${NS}.defs#alternativeName` } },
  applicationType: { type: "ref", ref: `${NS}.defs#applicationType` },
  firstReleasedAt: { type: "string", format: "datetime" },
  createdAt: { type: "string", format: "datetime" },
};

function publication(status: Publication["status"], publishedAt?: string, autoPublish = true): Publication {
  return {
    status,
    publishedAt,
    destination: HAPPYPROTO,
    rulePattern: `${NS}.*`,
    autoPublish,
  };
}

function seedLexicons(): FixtureLexicon[] {
  const recordSettings = (indexed: boolean): LexiconSettings => ({ indexed, defaultTokenCost: 3, autoPublish: true });
  const xrpcSettings = (tokenCost: number | null): LexiconSettings => ({ tokenCost, rateLimited: true, defaultTokenCost: 3, autoPublish: true });
  const games = { authorityDid: HAPPYPROTO.did, authorityHandle: HAPPYPROTO.handle };
  return [
    {
      nsid: `${NS}.game`,
      type: "record",
      source: "manual",
      json: recordDoc(`${NS}.game`, "A video game.", GAME_PROPERTIES, ["name", "createdAt"]),
      recordCount: 1_292_879_745,
      createdAt: ago(10 * DAY + 3 * HOUR),
      updatedAt: ago(9 * DAY + 2 * HOUR),
      revision: 7,
      settings: recordSettings(true),
      publication: publication("current", ago(9 * DAY + 2 * HOUR)),
      ...games,
    },
    {
      nsid: `${NS}.platform`,
      type: "record",
      source: "manual",
      json: recordDoc(
        `${NS}.platform`,
        "A platform games are released on.",
        {
          name: { type: "string", maxGraphemes: 64 },
          abbreviation: { type: "string", maxGraphemes: 16 },
          createdAt: { type: "string", format: "datetime" },
        },
        ["name", "createdAt"],
      ),
      recordCount: 214,
      createdAt: ago(10 * DAY),
      updatedAt: ago(2 * DAY + 5 * HOUR),
      revision: 3,
      settings: recordSettings(true),
      publication: publication("outdated", ago(6 * DAY)),
      ...games,
    },
    {
      nsid: `${NS}.company`,
      type: "record",
      source: "manual",
      json: recordDoc(
        `${NS}.company`,
        "A studio or publisher.",
        { name: { type: "string", maxGraphemes: 128 }, createdAt: { type: "string", format: "datetime" } },
        ["name", "createdAt"],
      ),
      recordCount: 0,
      createdAt: ago(1 * DAY + 4 * HOUR),
      updatedAt: ago(1 * DAY + 4 * HOUR),
      revision: 1,
      settings: recordSettings(false),
      publication: publication("unpublished"),
      ...games,
    },
    {
      nsid: `${NS}.getGame`,
      type: "query",
      source: "project",
      path: "src/lexicons/games/gamesgamesgamesgames/getGame.json",
      // HAP-548: a deployed project's lexicon the dashboard may change, and has.
      locked: false,
      editedSinceDeploy: { at: ago(3 * HOUR), by: HAPPYPROTO.did },
      json: queryDoc(
        `${NS}.getGame`,
        "Get all details for a game.",
        { required: ["uri"], properties: { uri: { type: "string", format: "at-uri" } } },
        { type: "object", required: ["game"], properties: { game: { type: "ref", ref: `${NS}.defs#gameView` } } },
      ),
      createdAt: ago(10 * DAY),
      updatedAt: ago(9 * DAY + 2 * HOUR),
      settings: xrpcSettings(5),
      publication: publication("current", ago(9 * DAY + 2 * HOUR)),
      ...games,
    },
    {
      nsid: `${NS}.listGames`,
      type: "query",
      source: "manual",
      json: queryDoc(
        `${NS}.listGames`,
        "List games, newest first.",
        {
          properties: {
            limit: { type: "integer", minimum: 1, maximum: 100, default: 25 },
            cursor: { type: "string" },
          },
        },
        {
          type: "object",
          required: ["games"],
          properties: {
            cursor: { type: "string" },
            games: { type: "array", items: { type: "ref", ref: `${NS}.defs#gameView` } },
          },
        },
      ),
      createdAt: ago(8 * DAY),
      updatedAt: ago(3 * HOUR),
      revision: 4,
      settings: xrpcSettings(null),
      publication: publication("outdated", ago(4 * DAY)),
      ...games,
    },
    {
      nsid: `${NS}.createGame`,
      type: "procedure",
      source: "manual",
      json: {
        lexicon: 1,
        id: `${NS}.createGame`,
        defs: {
          main: {
            type: "procedure",
            description: "Create a game record in the caller's repo.",
            input: {
              encoding: "application/json",
              schema: { type: "object", required: ["name"], properties: { name: { type: "string", maxGraphemes: 64 } } },
            },
            output: {
              encoding: "application/json",
              schema: { type: "object", required: ["uri"], properties: { uri: { type: "string", format: "at-uri" } } },
            },
          },
        },
      },
      createdAt: ago(8 * DAY),
      updatedAt: ago(8 * DAY),
      revision: 1,
      settings: xrpcSettings(10),
      publication: { ...publication("current", ago(8 * DAY)), lastError: { message: "The PDS answered 502 Bad Gateway.", at: ago(3 * HOUR) } },
      ...games,
    },
    {
      nsid: `${NS}.defs`,
      type: "definitions",
      source: "manual",
      json: {
        lexicon: 1,
        id: `${NS}.defs`,
        defs: {
          ageRating: { type: "object", properties: { organization: { type: "string" }, rating: { type: "string" } } },
          alternativeName: { type: "object", properties: { name: { type: "string" }, comment: { type: "string" } } },
          applicationType: { type: "string", knownValues: ["game", "dlc", "expansion", "bundle"] },
          gameView: { type: "object", properties: { uri: { type: "string", format: "at-uri" }, name: { type: "string" } } },
        },
      },
      createdAt: ago(10 * DAY),
      updatedAt: ago(5 * DAY),
      revision: 5,
      settings: { defaultTokenCost: 3, autoPublish: true },
      publication: publication("current", ago(5 * DAY)),
      ...games,
    },
    {
      nsid: "app.bsky.actor.profile",
      type: "record",
      source: "network",
      json: recordDoc(
        "app.bsky.actor.profile",
        "A declaration of a Bluesky account profile.",
        {
          displayName: { type: "string", maxGraphemes: 64, maxLength: 640 },
          description: { type: "string", maxGraphemes: 256, maxLength: 2560 },
          createdAt: { type: "string", format: "datetime" },
        },
        [],
        "literal:self",
      ),
      recordCount: 48_211,
      createdAt: ago(20 * DAY),
      updatedAt: ago(20 * DAY),
      lastFetchedAt: ago(2 * HOUR),
      backfill: true,
      settings: recordSettings(true),
      authorityDid: "did:plc:4v4y5r3lwsbtmsxhile2ljac",
      authorityHandle: "bsky.app",
    },
    {
      nsid: "com.example.search.doc",
      type: "record",
      source: "plugin",
      json: recordDoc("com.example.search.doc", "A document the search plugin indexes.", { title: { type: "string" }, body: { type: "string" } }, ["title"]),
      recordCount: 1_204,
      createdAt: ago(9 * DAY),
      updatedAt: ago(9 * DAY),
      revision: 1,
      backfill: true,
      settings: recordSettings(true),
      authorityDid: null,
      plugin: { id: "atmosphere-search" },
    },
    {
      nsid: "com.example.search.legacyDoc",
      type: "record",
      source: "plugin",
      json: recordDoc("com.example.search.legacyDoc", "The search plugin's older document shape.", { title: { type: "string" } }, ["title"]),
      recordCount: 37,
      createdAt: ago(40 * DAY),
      updatedAt: ago(40 * DAY),
      revision: 2,
      backfill: false,
      settings: recordSettings(true),
      authorityDid: null,
      plugin: { id: "atmosphere-search", droppedAt: ago(2 * DAY) },
    },
  ];
}

function stats(runs: number, meanMs: number, peakMiB: number, failures = 0): ScriptStats {
  return {
    window: "24h",
    runs,
    meanMs: runs ? meanMs : null,
    peakMemoryBytes: runs ? Math.round(peakMiB * 1024 * 1024) : null,
    failures,
  };
}

type FixtureScript = ScriptDetail;

function seedScripts(): FixtureScript[] {
  const lua = (body: string) => body.trim() + "\n";
  const make = (
    id: string,
    language: string,
    description: string | undefined,
    body: string,
    updated: number,
    s: ScriptStats,
    source: "project" | "manual" = "manual",
    path?: string,
  ): FixtureScript => {
    const { trigger, nsid } = splitScriptId(id);
    return {
      id,
      trigger,
      nsid,
      language,
      description,
      body,
      source,
      path,
      // HAP-548: a deployed project's script, editable here; not edited yet.
      locked: source === "project" ? false : undefined,
      editedSinceDeploy: null,
      updatedAt: ago(updated),
      runnable: true,
      stats: s,
    };
  };
  return [
    make(
      `record.create:${NS}.game`,
      "lua",
      "Store and normalize the record, then send a search document to Meilisearch.",
      lua(`
local search = require("happyview.search")

function handle(input, ctx)
  local game = input.record
  game.name = game.name:gsub("^%s+", ""):gsub("%s+$", "")
  search.index("games", { id = input.uri, name = game.name })
  return game
end`),
      9 * DAY + 2 * HOUR,
      stats(48_212, 2.2, 1.6, 3),
    ),
    make(
      `record.delete:${NS}.game`,
      "lua",
      "Remove the record from the index and from Meilisearch.",
      lua(`
local search = require("happyview.search")

function handle(input, ctx)
  search.remove("games", input.uri)
  return input
end`),
      9 * DAY + 2 * HOUR,
      stats(1_204, 1.1, 1.2),
    ),
    make(
      `labeler.apply:${NS}.game`,
      "lua",
      "Hide games labelled !takedown from listGames.",
      lua(`
function handle(input, ctx)
  if input.label.val == "!takedown" then
    ctx.db.hide(input.uri)
  end
  return input
end`),
      6 * DAY,
      stats(17, 0.9, 1.1),
    ),
    make(
      `xrpc.query:${NS}.getGame`,
      "lua",
      "Get all details for a game.",
      lua(`
local db = require("happyview.db")

function handle(input, ctx)
  local game = db.get(input.params.uri)
  if not game then
    return { status = 404, error = "GameNotFound" }
  end
  return { game = game }
end`),
      9 * DAY + 2 * HOUR,
      stats(756, 2.2, 1.6),
      "project",
      "src/lexicons/games/gamesgamesgamesgames/getGame.lua",
    ),
    make(
      `xrpc.query:${NS}.listGames`,
      "typescript",
      "List games, newest first.",
      `import { db } from "happyview";

export function handle(input: { params: { limit?: number; cursor?: string } }) {
  const page = db.list("${NS}.game", { limit: input.params.limit ?? 25, cursor: input.params.cursor });
  return { games: page.records, cursor: page.cursor };
}
`,
      3 * HOUR,
      stats(12_408, 6.8, 3.4, 12),
    ),
    make(
      `xrpc.procedure:${NS}.createGame`,
      "lua",
      undefined,
      lua(`
local repo = require("happyview.repo")

function handle(input, ctx)
  local uri = repo.create(ctx.viewer, "${NS}.game", input.body)
  return { uri = uri }
end`),
      8 * DAY,
      stats(0, 0, 0),
    ),
    make(
      "account:delete",
      "lua",
      "Remove a deleted account's games from Meilisearch.",
      lua(`
local search = require("happyview.search")

function handle(input, ctx)
  search.remove_by("games", { did = input.did })
end`),
      2 * DAY,
      stats(3, 4.1, 1.4),
    ),
    make(
      "job.run:export",
      "lua",
      "Write every game to a CSV export.",
      lua(`
local db = require("happyview.db")

function handle(input, ctx)
  local page = db.list("${NS}.game", { limit = 100, cursor = input.cursor })
  ctx.job.progress(#page.records)
  return { cursor = page.cursor }
end`),
      5 * DAY,
      stats(1, 840, 6.2),
    ),
    {
      ...make(
        `xrpc.query:${NS}.getReviews`,
        "lua",
        "The newest reviews, from before the v3 contract.",
        lua(V2_REVIEWS),
        40 * DAY,
        stats(310, 6.8, 2.1),
      ),
      needsMigration: ["db", "now"],
    },
    {
      ...make(`xrpc.query:${NS}.searchGames`, "rust", undefined, "", 3 * DAY, stats(9_204, 0.4, 0.8), "project", "modules/search"),
      locked: true,
      module: { module: "search", path: "modules/search", handler: "search_games", hash: "ab".repeat(32) },
    },
    {
      ...make(`record.index:${NS}.Legacy_Item`, "lua", "Indexes items from before the NSID rules tightened.", lua(LEGACY_ITEM), 200 * DAY, stats(12, 1.1, 0.9)),
      recreatable: false,
    },
    {
      ...make(`record.update:${NS}.game`, "lua", "Keep the search document in step with edits.", lua(GAME_UPDATE), 1 * DAY, stats(6_020, 1.9, 1.5), "project", "scripts/game-update.lua"),
      shadowsStored: true,
    },
  ];
}

const V2_REVIEWS = `
function handle()
  local rows = db.query({ collection = "${NS}.review", limit = 10 })
  return { reviews = rows.records, at = now() }
end`;

const LEGACY_ITEM = `
function handle(input, ctx)
  return input.record
end`;

const GAME_UPDATE = `
local search = require("happyview.search")

function handle(input, ctx)
  search.index("games", { id = input.uri, name = input.record.name })
  return input.record
end`;

/** As HappyView refuses a Lua body that still reads removed v2 globals, naming them for the Migrate dialog. */
function refuseRemovedGlobals(language: string, body: string): void {
  if (language !== "lua") return;
  const found = Object.keys(V2_REQUIRES).filter((name) => new RegExp(`(^|[^.\\w])${name}[.(]`).test(body) && !body.includes(`local ${name} =`));
  if (found.length > 0) throw new AdminApiError("invalid", `This script reads removed v2 globals: ${found.join(", ")}.`, { status: 400, removedGlobals: found });
}

/** The v2 globals the fixture codemod knows: a require for each, or a marker where there's no one-line rewrite. */
const V2_REQUIRES: Record<string, string | null> = { db: 'local db = require("happyview.db")', now: null };

/** A stand-in for HappyView's codemod: requires for the globals it can rewrite, a `-- codemod:` marker for the rest. */
export function fixtureCodemod(source: string): CodemodResult & { remaining: string[] } {
  const reads = (name: string) => new RegExp(`(^|[^.\\w])${name}[.(]`).test(source) && !source.includes(`local ${name} =`);
  const found = Object.keys(V2_REQUIRES).filter(reads);
  if (found.length === 0) return { source, notes: [], changed: false, remaining: [] };
  const requires = found.map((name) => V2_REQUIRES[name]).filter((line): line is string => line !== null);
  const marked = found.filter((name) => V2_REQUIRES[name] === null);
  const lines = source.split("\n");
  const notes = marked.map((name) => ({ line: Math.max(1, lines.findIndex((line) => line.includes(`${name}(`)) + 1), message: `${name}() was removed. Use require("internal.time").now().` }));
  const head = [...requires, ...marked.map((name) => `-- codemod: ${name}() was removed`)];
  const body = source.replace(/function handle\(\)/, "function handle(input, ctx)");
  return { source: `${head.join("\n")}\n\n${body}`, notes, changed: true, remaining: marked };
}

function seedServices(): Map<string, ServiceEntry[]> {
  const host: ServiceEntry = { id: "1", fragment: "#atproto_space_host", type: "AtprotoSpaceHost", access: "specific" };
  const appview: ServiceEntry = { id: "2", fragment: "#happyview", type: "HappyViewAppView", access: "all" };
  return new Map([
    [`${NS}.getGame`, [appview, host]],
    [`${NS}.listGames`, [appview]],
    [`${NS}.createGame`, [appview, host]],
  ]);
}

const FIXTURE_HV_ROTATION_KEY = "did:key:zQ3shhCGUqDKjStzuDxPkTxN6ujddP4RkEKJJouJGRRkaLGbg";
const REAUTHED = "hv-fixture-reauthed";

/** The fixture's sign-ins for an action, kept across the reload a sign-in makes. */
function reauthed(storage: Storage | undefined = globalThis.sessionStorage): Set<string> {
  try {
    return new Set(JSON.parse(storage?.getItem(REAUTHED) ?? "[]") as string[]);
  } catch {
    return new Set();
  }
}

function spendReauth(action: string, storage: Storage | undefined = globalThis.sessionStorage) {
  const held = reauthed(storage);
  if (!held.delete(action)) throw new AdminApiError("invalid", "Sign in again to confirm this.", { status: 401, code: "ReauthRequired" });
  storage?.setItem(REAUTHED, JSON.stringify([...held]));
}

/** What replacing `identity`'s document with `changes` would change, as the instance summarizes it. */
export function fixtureSpaceChange(identity: SpaceIdentity, changes: SpaceIdentityChanges): SpaceIdentityChange {
  const before = identity.rotationKeys.map((k) => k.key);
  const after = changes.rotationKeys ?? before;
  const changedKeys = (a: Record<string, unknown>, b: Record<string, unknown> | undefined) =>
    b ? [...new Set([...Object.keys(a), ...Object.keys(b)])].filter((k) => JSON.stringify(a[k]) !== JSON.stringify(b[k])).sort() : [];
  const methods = changedKeys(identity.verificationMethods, changes.verificationMethods);
  const services = changedKeys(identity.services, changes.services);
  const kept = after.filter((k) => before.includes(k));
  const warnings: string[] = [];
  if (methods.includes("atproto")) warnings.push("#atproto would no longer be this instance's key, so it can't sign the space's records.");
  if (services.includes("atproto_pds")) warnings.push("#atproto_pds would no longer point at this instance.");
  return {
    rotationKeysAdded: after.filter((k) => !before.includes(k)),
    rotationKeysRemoved: before.filter((k) => !after.includes(k)),
    rotationKeysReordered: kept.join() !== before.filter((k) => after.includes(k)).join(),
    verificationMethodsChanged: methods,
    servicesChanged: services,
    alsoKnownAsChanged: changes.alsoKnownAs !== undefined && changes.alsoKnownAs.join() !== identity.alsoKnownAs.join(),
    relinquishes: before.includes(FIXTURE_HV_ROTATION_KEY) && !after.includes(FIXTURE_HV_ROTATION_KEY),
    warnings,
  };
}

function fixtureSpaceIdentity(
  write: <T>(fn: () => T) => Promise<T>,
  identityOf: (id: string) => SpaceIdentity,
  handoffOf: (id: string) => SpaceHandoffStatus,
  settings: Map<string, InstanceSetting>,
): SpaceIdentityActions {
  const confirm = (identity: SpaceIdentity, confirmDid: string) => {
    if (confirmDid !== identity.did) throw new AdminApiError("invalid", "confirmDid must be the space's DID", { status: 400 });
    if (!identity.happyviewCanSign) throw new AdminApiError("invalid", "This instance's rotation key is no longer on the DID.", { status: 409 });
  };
  const apply = (identity: SpaceIdentity, changes: SpaceIdentityChanges, summary: SpaceIdentityChange) => {
    if (changes.rotationKeys) {
      const holders = new Map(identity.rotationKeys.map((k) => [k.key, k.holder]));
      identity.rotationKeys = changes.rotationKeys.map((key) => ({ key, holder: holders.get(key) ?? "other" }));
    }
    if (changes.verificationMethods) identity.verificationMethods = changes.verificationMethods;
    if (changes.services) identity.services = changes.services;
    if (changes.alsoKnownAs) identity.alsoKnownAs = changes.alsoKnownAs;
    identity.happyviewCanSign = identity.rotationKeys.some((k) => k.key === FIXTURE_HV_ROTATION_KEY);
    const at = new Date().toISOString();
    identity.operations.unshift({ id: `op-${identity.operations.length + 1}`, prev: identity.headCid, summary, state: "submitted", actorDid: OWNERS[1]!.did, createdAt: at });
    identity.headCid = fakeCid(identity.operations.length * 31);
    identity.headCreatedAt = at;
    return summary;
  };
  const settleMove = (id: string, confirmDid: string, kind: "cancel" | "finish" | "abandon") =>
    write(() => {
      const status = handoffOf(id);
      const move = status.handoff?.kind === "user_authority" && status.handoff.state === "active" ? status.handoff : null;
      if (confirmDid !== identityOf(id).did) throw new AdminApiError("invalid", "confirmDid must be the space's DID", { status: 400 });
      if (!move) throw new AdminApiError("invalid", "no move to the creator's PDS is under way", { status: 409 });
      if (kind === "finish" && !move.move?.heldAt) throw new AdminApiError("invalid", "this move isn't held", { status: 409 });
      if (kind === "cancel" && move.move?.importStartedAt) throw new AdminApiError("invalid", "this move's import was already sent", { status: 409 });
      spendReauth(`move-${kind}:${id}`);
      move.state = kind === "finish" ? "completed" : "cancelled";
      status.hosting = kind === "finish" ? "delegated" : "hosted";
    });
  return {
    addRotationKey: (id, { key, position = 0, confirmDid }) =>
      write(() => {
        const identity = identityOf(id);
        confirm(identity, confirmDid);
        if (!key.startsWith("did:key:")) throw new AdminApiError("invalid", "A rotation key is a did:key.", { status: 400 });
        const keys = identity.rotationKeys.map((k) => k.key);
        if (keys.includes(key)) throw new AdminApiError("invalid", "That key is already listed.", { status: 400 });
        if (keys.length >= 5) throw new AdminApiError("invalid", "A DID has at most 5 rotation keys.", { status: 400 });
        keys.splice(Math.min(position, keys.length), 0, key);
        const changes = { rotationKeys: keys };
        const summary = fixtureSpaceChange(identity, changes);
        spendReauth(`rotation-keys:${id}`);
        return apply(identity, changes, summary);
      }),
    previewOperation: (id, changes) => write(() => fixtureSpaceChange(identityOf(id), changes)),
    submitOperation: (id, changes, { confirmDid, relinquish, acknowledgeWarnings }) =>
      write(() => {
        const identity = identityOf(id);
        confirm(identity, confirmDid);
        const summary = fixtureSpaceChange(identity, changes);
        if (summary.relinquishes && !relinquish) throw new AdminApiError("invalid", "This drops the instance's rotation key: confirm it.", { status: 400 });
        if (summary.warnings.length && !acknowledgeWarnings) throw new AdminApiError("invalid", summary.warnings.join(" "), { status: 400 });
        spendReauth(`operations:${id}`);
        return apply(identity, changes, summary);
      }),
    exportRotationKey: (id, confirmDid) =>
      write(() => {
        const identity = identityOf(id);
        confirm(identity, confirmDid);
        spendReauth(`export:${id}`);
        return { did: identity.did, keyType: "secp256k1", publicKey: FIXTURE_HV_ROTATION_KEY, privateKeyMultibase: "z42twFixtureOnlyNotARealKeyAAAAAAAAAAAAAAAAAAAAAAAAAA" };
      }),
    startHandoff: (id, input) =>
      write(() => {
        const status = handoffOf(id);
        confirm(identityOf(id), input.confirmDid);
        if (status.hosting !== "hosted") throw new AdminApiError("invalid", "this space is already being handed off", { status: 409 });
        if (!/^https:\/\/[^/]+$/.test(input.targetPds.trim())) throw new AdminApiError("invalid", "targetPds must be an https:// origin", { status: 400 });
        if (!input.confirmNewMembersNeedSpacesPds) throw new AdminApiError("invalid", "confirmNewMembersNeedSpacesPds is required", { status: 400 });
        spendReauth(`handoff:${id}`);
        const at = new Date().toISOString();
        status.hosting = "handing_off";
        status.handoff = {
          id: `ho-${id.slice(-4)}-${Date.now()}`,
          kind: "space_did",
          targetPds: input.targetPds.trim(),
          handle: "",
          step: "frozen",
          state: "active",
          error: null,
          startedBy: OWNERS[1]!.did,
          switchedAt: null,
          watchUntil: null,
          createdAt: at,
          updatedAt: at,
          move: null,
        };
        return { id: status.handoff.id };
      }),
    cancelHandoff: (id, handoffId, confirmDid) =>
      write(() => {
        const status = handoffOf(id);
        confirm(identityOf(id), confirmDid);
        if (status.handoff?.id !== handoffId || status.handoff.state !== "active") throw new AdminApiError("invalid", "this hand-off isn't under way", { status: 409 });
        spendReauth(`handoff-cancel:${handoffId}`);
        status.handoff.state = "cancelled";
        status.hosting = "hosted";
      }),
    undelegate: (id, confirmDid) =>
      write(() => {
        const status = handoffOf(id);
        confirm(identityOf(id), confirmDid);
        if (status.hosting !== "delegated") throw new AdminApiError("invalid", "this space is hosted here", { status: 409 });
        spendReauth(`undelegate:${id}`);
        status.hosting = "hosted";
      }),
    cancelMove: (id, confirmDid) => settleMove(id, confirmDid, "cancel"),
    finishMove: (id, confirmDid) => settleMove(id, confirmDid, "finish"),
    abandonMove: (id, confirmDid) => settleMove(id, confirmDid, "abandon"),
    releaseMove: (id, confirmDid, checked) =>
      write(() => {
        const status = handoffOf(id);
        const move = status.handoff?.kind === "user_authority" && status.handoff.state === "active" ? status.handoff : null;
        if (confirmDid !== identityOf(id).did) throw new AdminApiError("invalid", "confirmDid must be the space's DID", { status: 400 });
        if (!move?.move?.heldAt) throw new AdminApiError("invalid", "this move isn't held", { status: 409 });
        if (!checked?.trim()) {
          throw Object.assign(new AdminApiError("invalid", "a space is, or may be, still at this address on the creator's PDS", { status: 409, code: "CopyRemains" }), {
            detail: "Delete it there, or note what you checked to find none.",
          });
        }
        spendReauth(`move-release:${id}`);
        move.state = "cancelled";
        status.hosting = "hosted";
      }),
    setHandoffSetting: (key, value) =>
      write(() => {
        if (value !== "off" && value !== HANDOFF_SETTINGS[key]) throw new AdminApiError("invalid", `the value must be 'off' or '${HANDOFF_SETTINGS[key]}'`, { status: 400 });
        spendReauth(`setting:${key}`);
        settings.set(key, { key, value, source: "database" });
      }),
    reauthSignIn: async (action, returnTo) => {
      const held = reauthed();
      held.add(action);
      globalThis.sessionStorage?.setItem(REAUTHED, JSON.stringify([...held]));
      return returnTo;
    },
  };
}

const OWNERS = [
  { did: "did:web:gamesgamesgamesgames.games", handle: "gamesgamesgamesgames.games" },
  { did: "did:plc:fxdanaaaaaaaaaaaaaaaaaaa", handle: "dana.test" },
  { did: "did:plc:z72i7hdynmk6r22z27h6tvur", handle: "bsky.app" },
  { did: "did:plc:fxerinaaaaaaaaaaaaaaaaaa", handle: "erin.test" },
];

const app = (host: string): SpaceRule => ({ kind: "app", app: `did:web:${host}#space_app` });
/** Spaces 5 and 6 pair a managing app with a member list, or name two apps: the retired shapes. */
const FIXTURE_SPACE_POLICIES: Pick<Space, "readPolicy" | "writePolicy" | "appAccess">[] = [
  { readPolicy: { kind: "public" }, writePolicy: { kind: "members" }, appAccess: { kind: "open" } },
  { readPolicy: { kind: "members" }, writePolicy: { kind: "members" }, appAccess: { kind: "open" } },
  { readPolicy: { kind: "members" }, writePolicy: { kind: "members" }, appAccess: { kind: "allow-list", allowed: ["https://retro.example/client-metadata.json"] } },
  { readPolicy: app("indie.example"), writePolicy: app("indie.example"), appAccess: { kind: "open" } },
  { readPolicy: { kind: "members" }, writePolicy: { kind: "members" }, appAccess: { kind: "open" } },
  { readPolicy: app("puzzles.example"), writePolicy: { kind: "members" }, appAccess: { kind: "allow-list", allowed: ["https://puzzles.example/client-metadata.json"] } },
  { readPolicy: app("racing.example"), writePolicy: app("laps.example"), appAccess: { kind: "open" } },
];

/** A managing app beside a member list or an allow list, or two managing apps: no policy describes these. */
function retiredShape({ readPolicy, writePolicy, appAccess }: Pick<Space, "readPolicy" | "writePolicy" | "appAccess">): boolean {
  const apps = new Set([readPolicy, writePolicy].flatMap((rule) => (rule.kind === "app" ? [rule.app] : [])));
  if (apps.size === 0) return false;
  return apps.size > 1 || readPolicy.kind === "members" || writePolicy.kind === "members" || appAccess.kind === "allow-list";
}

const FIXTURE_BLOB_SVG = '<svg xmlns="http://www.w3.org/2000/svg" width="160" height="90" viewBox="0 0 160 90"><rect width="160" height="90" fill="#2b3a55"/><circle cx="52" cy="45" r="22" fill="#e8c547"/><rect x="88" y="26" width="44" height="38" rx="6" fill="#7fb7be"/></svg>';

/** A space's records, newest first: posts by its members and a guest, every fourth with an image. */
function seedSpaceRecords(space: Space, i: number): SpaceRecord[] {
  const authors = [...OWNERS.slice(0, 2 + (i % 3)).map((o) => o.did), "did:plc:fxguestaaaaaaaaaaaaaaaaa"];
  return Array.from({ length: Math.max(6, 26 - 3 * i) }, (_, n) => {
    const did = authors[n % authors.length]!;
    const collection = n % 3 === 2 ? `${NS}.reaction` : `${NS}.post`;
    const rkey = `3l${fakeCid(i * 100 + n).slice(-11)}`;
    const at = new Date(NOW - (n + 1) * 47 * 60_000 - i * HOUR).toISOString();
    const value =
      collection === `${NS}.post`
        ? { $type: collection, text: ["Anyone up for a run tonight?", "New personal best on the second level.", "Pinned the schedule for the weekend.", "Who has the spare controller?"][n % 4], createdAt: at, ...(n % 4 === 0 ? { image: { $type: "blob", ref: { $link: fakeCid(5000 + i * 100 + n) }, mimeType: "image/svg+xml", size: FIXTURE_BLOB_SVG.length } } : {}) }
        : { $type: collection, subject: `at://${authors[(n + 1) % authors.length]}/${NS}.post/3l${fakeCid(i * 100 + n - 1).slice(-11)}`, reaction: "gg", createdAt: at };
    return { uri: `${space.uri}/${did}/${collection}/${rkey}`, did, collection, rkey, cid: fakeCid(3000 + i * 100 + n), indexedAt: at, value };
  });
}

/** A stable pseudo-random CID-like string per seed. */
function fakeCid(seed: number): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz234567";
  let x = (seed * 2654435761) >>> 0;
  let out = "bafyrei";
  for (let i = 0; i < 52; i++) {
    // xorshift32, in 32-bit integers so it never loses precision.
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
    x >>>= 0;
    out += alphabet[x % 32];
  }
  return out;
}

function fakeTid(seed: number): string {
  const alphabet = "234567abcdefghijklmnopqrstuvwxyz";
  let n = 1_764_000_000_000_000 - seed * 7_919_000;
  let out = "";
  for (let i = 0; i < 13; i++) {
    out = alphabet[n % 32] + out;
    n = Math.floor(n / 32);
  }
  return out;
}

const GAME_NAMES = ["Outer Wilds", "Celeste", "Hades", "Disco Elysium", "Return of the Obra Dinn", "Tunic", "Hollow Knight", "Inscryption"];

/** The record at position `index` (0 is the newest) of a collection. */
function recordAt(lexicon: FixtureLexicon, index: number): IndexedRecord {
  const owner = OWNERS[index % OWNERS.length]!;
  const isGame = lexicon.nsid === `${NS}.game`;
  const rkey = isGame ? `igdb-${429269 - index}` : lexicon.nsid === "app.bsky.actor.profile" ? "self" : fakeTid(index);
  const indexedAt = new Date(NOW - index * 37 * MINUTE - 1_000).toISOString();
  const createdAt = new Date(NOW - index * 37 * MINUTE - 61_000).toISOString();
  const name = GAME_NAMES[index % GAME_NAMES.length]!;
  const value = isGame
    ? { $type: lexicon.nsid, name, summary: `${name}, as catalogued by IGDB.`, applicationType: "game", createdAt }
    : lexicon.nsid === "app.bsky.actor.profile"
      ? { $type: lexicon.nsid, displayName: owner.handle, createdAt }
      : { $type: lexicon.nsid, name: `${name} ${index}`, createdAt };
  // A profile is one per account, so its owner varies with the page instead.
  const did = lexicon.nsid === "app.bsky.actor.profile" ? `did:plc:fixture${String(index).padStart(6, "0")}` : owner.did;
  return {
    uri: `at://${did}/${lexicon.nsid}/${rkey}`,
    did,
    handle: lexicon.nsid === "app.bsky.actor.profile" ? `user${index}.bsky.social` : owner.handle,
    collection: lexicon.nsid,
    rkey,
    cid: fakeCid(index + lexicon.nsid.length),
    createdAt,
    indexedAt,
    value,
    labels:
      index === 3
        ? [{ value: "!warn", source: "did:plc:ar7c4by46qjdydhdevvrndac" }]
        : index === 5
          ? [
              { value: "graphic-media", source: did },
              { value: "spam", source: "did:plc:ar7c4by46qjdydhdevvrndac" },
            ]
          : [],
  };
}

/** A backfill's own record, as HappyView's backfill routes keep it. */
function backfillInfo(info: Partial<BackfillInfo>): BackfillInfo {
  return {
    collection: null,
    did: null,
    scope: "network",
    source: "crawl",
    stage: "completed",
    totalRepos: null,
    resolvedRepos: null,
    processedRepos: null,
    totalRecords: null,
    discoveryComplete: true,
    discoveryUnfinished: [],
    recentCompletionsLimit: null,
    note: null,
    replay: null,
    hooks: null,
    rateLimited: 0,
    ...info,
  };
}

const hookStats = (stats: Partial<HookStats> & { done: number }): HookStats => ({
  failed: 0,
  timeouts: 0,
  deadLettered: 0,
  ratePerS: 0,
  avgRatePerS: 0,
  etaS: null,
  scriptShare: null,
  ...stats,
});

function seedJobs(): Job[] {
  const types = ["happyview.backfill", "happyview.delete-collection", "export", "happyview.reconcile-collection", "reindex"];
  const jobs: Job[] = [];
  const iso = (ms: number) => new Date(NOW - ms).toISOString();
  // The newest first: one running, one paused, one pending, then history.
  jobs.push({
    id: "7c9e6679-7425-40de-944b-e07fc1f90ae7",
    type: "happyview.backfill",
    status: "running",
    input: { collection: `${NS}.game`, dids: "all" },
    progress: { processed: 812_004_221, total: 1_292_879_745, rate_per_s: 41_822 },
    result: null,
    error: null,
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(3 * HOUR + 40 * MINUTE),
    startedAt: iso(3 * HOUR + 39 * MINUTE),
    completedAt: null,
    backfill: backfillInfo({
      collection: `${NS}.game`,
      stage: "resolving_and_fetching",
      totalRepos: 48_210,
      resolvedRepos: 40_118,
      processedRepos: 31_877,
      totalRecords: 812_004_221,
      discoveryComplete: false,
      recentCompletionsLimit: 1000,
      hooks: hookStats({ done: 811_990_004, failed: 18, timeouts: 4, deadLettered: 3, ratePerS: 41_822, avgRatePerS: 39_410, etaS: 11_470, scriptShare: 0.024 }),
      rateLimited: 37,
    }),
  });
  // Trezy's walk (Dec 3): a finished store pass, which reads records against an estimated total: complete.
  jobs.push({
    id: "5df1b3f6-ebe1-4ad6-9e74-46e2113cc32f",
    type: "happyview.backfill",
    status: "completed",
    input: { collection: "site.standard.document", scope: "network", source: "store-pass" },
    progress: { processed: 6_039_999, total: 6_431_717, unit: "records" },
    summary: { processed: 6_039_999, total: 6_431_717, unit: "records", stage: "completed", recordsSeen: null, recordsWritten: null, ratePerS: null, etaS: null },
    result: null,
    error: null,
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(4 * HOUR + 30 * MINUTE),
    startedAt: iso(4 * HOUR + 30 * MINUTE),
    completedAt: iso(31 * MINUTE),
    backfill: backfillInfo({
      collection: "site.standard.document",
      source: "store-pass",
      stage: "pending",
      totalRepos: 6_431_717,
      processedRepos: 6_039_999,
      hooks: hookStats({ done: 6_039_999, failed: 12, timeouts: 3, deadLettered: 2, avgRatePerS: 3_270, scriptShare: 0.041 }),
    }),
  });
  // Trezy's walk (Dec 3 round 2), ob-ops' cause: a one-repo backfill on a store tenant. Every collection is the
  // store's to backfill, so it skips the repo, completes in milliseconds and says why in its note. Nothing failed.
  jobs.push({
    id: "80ed5099-17ee-412e-9651-08d7e9426111",
    type: "happyview.backfill",
    status: "completed",
    input: { dids: ["did:plc:fxdanaaaaaaaaaaaaaaaaaaa"], source: "auto" },
    progress: { processed: 0, total: 1, unit: "repos" },
    summary: { processed: 0, total: 1, unit: "repos", stage: "completed", recordsSeen: 0, recordsWritten: null, ratePerS: null, etaS: null },
    result: { note: "Each collection is backfilled by its own job." },
    error: null,
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(2 * HOUR),
    startedAt: iso(2 * HOUR),
    completedAt: iso(2 * HOUR),
    backfill: backfillInfo({
      scope: "dids",
      did: "did:plc:fxdanaaaaaaaaaaaaaaaaaaa",
      source: "auto",
      totalRepos: 1,
      processedRepos: 0,
      totalRecords: 0,
      note: "Each collection is backfilled by its own job.",
    }),
  });
  // A backfill that really failed: its error says why.
  jobs.push({
    id: "6b1c2d3e-4f50-4617-8899-aabbccddeeff",
    type: "happyview.backfill",
    status: "completed",
    input: { collection: `${NS}.platform`, source: "crawl" },
    progress: { processed: 0, total: 0, unit: "repos" },
    summary: null,
    result: null,
    error: "The relay didn't answer listReposByCollection: connection refused.",
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(2 * HOUR + 10 * MINUTE),
    startedAt: iso(2 * HOUR + 10 * MINUTE),
    completedAt: iso(2 * HOUR + 9 * MINUTE),
    backfill: backfillInfo({ collection: `${NS}.platform`, stage: "discovering_repos", totalRepos: 0, processedRepos: 0 }),
  });
  // A crawl from before discovery paused on relay errors: it completed with the listing unfinished.
  jobs.push({
    id: "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d",
    type: "happyview.backfill",
    status: "completed",
    input: { collection: `${NS}.genre`, source: "crawl" },
    progress: { processed: 3_812, total: 3_812, unit: "repos" },
    summary: null,
    result: null,
    error: null,
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(2 * HOUR + 30 * MINUTE),
    startedAt: iso(2 * HOUR + 30 * MINUTE),
    completedAt: iso(2 * HOUR + 12 * MINUTE),
    backfill: backfillInfo({
      collection: `${NS}.genre`,
      totalRepos: 3_812,
      resolvedRepos: 3_812,
      processedRepos: 3_812,
      totalRecords: 41_906,
      discoveryUnfinished: [{ collection: `${NS}.genre`, relayCursor: "3m2xq7c4kb22" }],
    }),
  });
  // Paused by HappyView itself: the relay kept failing partway through the listing.
  jobs.push({
    id: "f1e2d3c4-b5a6-4978-8a6b-5c4d3e2f1a0b",
    type: "happyview.backfill",
    status: "paused",
    input: { collection: `${NS}.company`, scope: "network", source: "crawl" },
    progress: { processed: 2_204, total: 5_120, unit: "repos", stage: "resolving_and_fetching" },
    result: null,
    error: "Discovery paused: the relay failed 5 pages in a row. Resume lists the collection again from its saved cursor.",
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(70 * MINUTE),
    startedAt: iso(70 * MINUTE),
    completedAt: null,
    backfill: backfillInfo({
      collection: `${NS}.company`,
      stage: "resolving_and_fetching",
      totalRepos: 5_120,
      resolvedRepos: 3_410,
      processedRepos: 2_204,
      totalRecords: 19_870,
      discoveryComplete: false,
      discoveryUnfinished: [{ collection: `${NS}.company`, relayCursor: "3m2yd5w6ab01" }],
      recentCompletionsLimit: 1000,
      rateLimited: 4,
    }),
  });
  // A replay that failed partway: it resumes from its saved sweeps.
  jobs.push({
    id: "d4c3b2a1-0f9e-48d7-b6a5-948372615a0b",
    type: "happyview.backfill",
    status: "failed",
    input: { collection: `${NS}.review`, scope: "network", source: "replay" },
    progress: { unit: "repos", stage: "replaying" },
    result: null,
    error: "The archive answered 503 for segment 1841.",
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(6 * HOUR),
    startedAt: iso(6 * HOUR),
    completedAt: iso(5 * HOUR + 12 * MINUTE),
    backfill: backfillInfo({
      collection: `${NS}.review`,
      source: "replay",
      stage: "replaying",
      totalRecords: 412_908,
      replay: { afterSeq: 0, throughSeq: 41_220_877, tipSeq: 92_004_112, bytes: 3_412_771_840, blocksFailed: 4 },
    }),
  });
  // A finished crawl that gave up on some repos (their failures recorded, some retryable).
  jobs.push({
    id: "c0a1f2e3-5b6d-4e7f-8a9b-0c1d2e3f4a5b",
    type: "happyview.backfill",
    status: "completed",
    input: { collection: `${NS}.review`, scope: "network", source: "crawl" },
    progress: { processed: 9_610, total: 10_000, unit: "repos" },
    summary: { processed: 9_610, total: 10_000, unit: "repos", stage: "completed", recordsSeen: 88_410, recordsWritten: null, ratePerS: null, etaS: null },
    result: null,
    error: null,
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(9 * HOUR),
    startedAt: iso(9 * HOUR),
    completedAt: iso(8 * HOUR),
    backfill: backfillInfo({
      collection: `${NS}.review`,
      totalRepos: 10_000,
      resolvedRepos: 9_850,
      processedRepos: 9_610,
      totalRecords: 88_410,
      recentCompletionsLimit: 1000,
      hooks: hookStats({ done: 88_410, failed: 6, timeouts: 1, avgRatePerS: 512, scriptShare: 0.12 }),
      rateLimited: 214,
    }),
  });
  jobs.push({
    id: "a3bb189e-8bf9-3888-9912-ace4e6543002",
    type: "happyview.reconcile-collection",
    status: "paused",
    input: { collection: `${NS}.platform`, dry_run: true },
    progress: { dids_checked: 120, missing_total: 3 },
    result: null,
    error: null,
    createdBy: HAPPYPROTO.did,
    attempt: 1,
    createdAt: iso(5 * HOUR),
    startedAt: iso(5 * HOUR - 10_000),
    completedAt: null,
  });
  jobs.push({
    id: "e7d2b1f0-3c4a-4b8e-9d21-6f0a1b2c3d4e",
    type: "export",
    status: "pending",
    input: { collection: `${NS}.company` },
    progress: {},
    result: null,
    error: null,
    createdBy: HAPPYPROTO.did,
    attempt: 0,
    createdAt: iso(2 * MINUTE),
    startedAt: null,
    completedAt: null,
    notBefore: new Date(NOW + 10 * MINUTE).toISOString(),
  });
  for (let i = 0; i < 42; i++) {
    const failed = i % 9 === 4;
    const created = (6 + i * 7) * HOUR;
    jobs.push({
      id: `0000${String(i).padStart(4, "0")}-0000-4000-8000-${String(100000000000 + i * 7919)}`,
      type: types[i % types.length]!,
      status: failed ? "failed" : i % 13 === 7 ? "cancelled" : "completed",
      input: { collection: i % 2 ? `${NS}.game` : `${NS}.platform` },
      progress: { processed: 1000 + i * 137 },
      result: failed ? null : { processed: 1000 + i * 137 },
      error: failed ? "script timed out after 30s on record igdb-4" + (2000 + i) : null,
      createdBy: HAPPYPROTO.did,
      attempt: failed ? 4 : 1,
      createdAt: iso(created),
      startedAt: iso(created - 4_000),
      completedAt: iso(created - 4_000 - (20 + i) * MINUTE),
      ...(types[i % types.length] === "happyview.reconcile-collection" ? { scheduleId: "nightly-reconcile", maxRetries: 3, retries: failed ? 3 : 0 } : {}),
      ...(types[i % types.length] === "happyview.backfill"
        ? { backfill: backfillInfo({ collection: i % 2 ? `${NS}.game` : `${NS}.platform`, totalRepos: 1000 + i * 137, processedRepos: 1000 + i * 137 }) }
        : {}),
    });
  }
  return jobs;
}

function seedSchedules(): JobSchedule[] {
  const at = (ms: number) => new Date(NOW + ms).toISOString();
  return [
    {
      id: "nightly-reconcile",
      jobType: "happyview.reconcile-collection",
      cron: "0 3 * * *",
      intervalSecs: null,
      input: { collection: `${NS}.platform`, dry_run: false },
      enabled: true,
      missed: "run_once",
      maxRetries: 3,
      backoffMs: 30_000,
      nextRunAt: at(9 * HOUR),
      lastJobId: "00000003-0000-4000-8000-100000023757",
      lastRunAt: at(-15 * HOUR),
      createdBy: HAPPYPROTO.did,
      createdAt: at(-30 * DAY),
      source: "admin",
    },
    {
      id: "weekly-digest",
      jobType: "digest",
      cron: null,
      intervalSecs: 7 * 86_400,
      input: {},
      enabled: true,
      missed: "skip",
      maxRetries: 0,
      backoffMs: null,
      nextRunAt: at(2 * DAY),
      lastJobId: null,
      lastRunAt: null,
      createdBy: HAPPYPROTO.did,
      createdAt: at(-12 * DAY),
      source: "project",
    },
    {
      id: "cache.com.example.feed.getHot",
      jobType: "happyview.cache-refresh",
      cron: null,
      intervalSecs: 300,
      input: { nsid: "com.example.feed.getHot" },
      enabled: false,
      missed: "skip",
      maxRetries: 1,
      backoffMs: 5_000,
      nextRunAt: at(4 * MINUTE),
      lastJobId: null,
      lastRunAt: at(-2 * DAY),
      createdBy: HAPPYPROTO.did,
      createdAt: at(-5 * DAY),
      source: "cache",
    },
  ];
}

/** What the fixture's backfills couldn't fetch, by kind. */
function seedFailures(): Map<string, BackfillFailures["counts"]> {
  return new Map([
    [
      "7c9e6679-7425-40de-944b-e07fc1f90ae7",
      [
        { kind: "timeout", count: 120, retryable: true },
        { kind: "dns_failure", count: 14, retryable: false },
      ],
    ],
    [
      "c0a1f2e3-5b6d-4e7f-8a9b-0c1d2e3f4a5b",
      [
        { kind: "timeout", count: 234, retryable: true },
        { kind: "repo_deactivated", count: 117, retryable: false },
        { kind: "did_doc_not_found", count: 39, retryable: false },
      ],
    ],
    ["d4c3b2a1-0f9e-48d7-b6a5-948372615a0b", [{ kind: "replay_block", count: 4, retryable: true }]],
  ]);
}

const FAILURE_MESSAGES: Record<string, string> = {
  timeout: "the data server didn't answer within 30s",
  dns_failure: "the data server's domain didn't resolve",
  repo_deactivated: "RepoDeactivated: the account is deactivated",
  did_doc_not_found: "the DID document answered 404",
  replay_block: "the archive answered 503 for this block",
};

/** A fixture DID: did:plc and 24 base32 characters. */
function fixtureDid(seed: number): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz234567";
  let n = seed * 2_654_435_761 + 97;
  let out = "";
  for (let i = 0; i < 24; i++) {
    out += alphabet[Math.abs(n) % 32];
    n = Math.floor(n / 7) + i * 131 + seed;
  }
  return `did:plc:${out}`;
}

/** Who backfills a collection in the fixture, and what it says about it. */
function collectionSummary(nsid: string): BackfillCollection {
  if (nsid === `${NS}.game`) {
    return { executor: "network-store", summary: { message: "The network store is crawling this collection.", records: 1_292_879_745, state: "running", retryAt: null } };
  }
  if (nsid === "site.standard.document") {
    return { executor: "network-store", summary: { message: "The network store holds this collection.", records: 6_431_717, state: "complete", retryAt: null } };
  }
  return { executor: null, summary: null };
}

const PDS_HOSTS = ["https://pds-1.example.net", "https://pds-2.example.net", "https://pds.self-hosted.example.org"];

/** Some of HappyView's protected types (event_log.rs): a purge leaves them. */
const PROTECTED_EVENT = /^(space\.|space_inspector\.|event_logs\.|auth\.reauthenticated)/;

/** HappyView's subject filter, `subject LIKE '%<filter>%'`: % and _ in the filter match as LIKE patterns. */
export function subjectLike(subject: string | null, filter: string): boolean {
  const pattern = filter.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/%/g, ".*").replace(/_/g, ".");
  return new RegExp(pattern, "s").test(subject ?? "");
}

/** Whether a purge with `filter` takes `e`: as HappyView's, it never takes a protected entry. */
function purged(e: LogEvent, filter: EventPurgeFilter): boolean {
  if (PROTECTED_EVENT.test(e.type)) return false;
  if (filter.eventType && e.type !== filter.eventType) return false;
  if (filter.severity && !filter.severity.split(",").includes(e.severity)) return false;
  if (filter.category && !filter.category.split(",").some((c) => e.type.startsWith(`${c}.`))) return false;
  if (filter.subject && !subjectLike(e.subject, filter.subject)) return false;
  if (filter.after && e.createdAt < filter.after) return false;
  return !filter.before || e.createdAt < filter.before;
}

/** What the failed reindex job (seedJobs, i = 4) logged before it timed out. */
export const FAILED_JOB_ID = "00000004-0000-4000-8000-100000031676";

function seedJobLogs(): Map<string, JobLog[]> {
  const started = NOW - 34 * HOUR + 4_000;
  const lines: [JobLog["level"], string][] = [
    ["info", "reindexing games 1-500"],
    ["info", "reindexing games 501-1000"],
    ["warn", "igdb-2036: no cover art, indexing without it"],
    ["info", "reindexing games 1001-1500"],
    ["error", "igdb-2036: cover lookup timed out after 25s"],
  ];
  return new Map([[FAILED_JOB_ID, lines.map(([level, message], i) => ({ id: `log-${i + 1}`, level, message, at: new Date(started + i * 6_000).toISOString() }))]]);
}

function seedEvents(): LogEvent[] {
  const kinds: { type: string; severity: string; subject: string; detail: Record<string, unknown> }[] = [
    { type: "lexicon.published", severity: "info", subject: `${NS}.game`, detail: { did: HAPPYPROTO.did } },
    { type: "record.indexed", severity: "info", subject: `at://did:plc:fxdanaaaaaaaaaaaaaaaaaaa/${NS}.game/igdb-429269`, detail: {} },
    { type: "script.error", severity: "error", subject: `${NS}.listGames`, detail: { error: "attempt to index a nil value (field 'cursor')", method: `${NS}.listGames` } },
    { type: "backfill.progress", severity: "info", subject: `${NS}.game`, detail: { processed: 812_004_221 } },
    { type: "rate_limit.exceeded", severity: "warn", subject: "hvc_8f3a1c", detail: { method: `${NS}.getGame`, retry_after_s: 4 } },
    { type: "user.permissions_updated", severity: "info", subject: "did:plc:fxerinaaaaaaaaaaaaaaaaaa", detail: { added: ["lexicons:publish"] } },
    { type: "lexicon.publish_failed", severity: "error", subject: `${NS}.platform`, detail: { error: "DNS record names another DID" } },
    {
      type: "script.error",
      severity: "error",
      subject: `${NS}.getGame`,
      detail: {
        error: "attempt to compare nil with number",
        errorType: "runtime",
        line: 4,
        method: `${NS}.getGame`,
        caller_did: "did:plc:fxdanaaaaaaaaaaaaaaaaaaa",
        duration_ms: 12,
        params: { uri: `at://${HAPPYPROTO.did}/${NS}.game/igdb-429269` },
        script_source: 'local game = db.get(params.uri)\nif not game then return nil end\nlocal score = game.rating\nif score > 90 then\n  game.badge = "classic"\nend\nreturn game\n',
      },
    },
    { type: "plugin.log", severity: "warn", subject: "atmosphere-search", detail: { level: "warn", message: "The search index is 3 hours behind.\nReindexing in the background." } },
    {
      type: "space.access_granted",
      severity: "info",
      subject: "at://did:web:cartridge.happyview.dev/space/games.gamesgamesgamesgames.party/main",
      detail: { grant_id: "grant-fixture-1", reason: "Checking a report about spam in the main hall.", scope: "space", duration_minutes: 30 },
    },
  ];
  return Array.from({ length: 120 }, (_, i) => {
    const kind = kinds[i % kinds.length]!;
    return {
      id: `ev-${String(i).padStart(5, "0")}`,
      type: kind.type,
      severity: kind.severity,
      actorDid: i % 3 === 0 ? HAPPYPROTO.did : null,
      subject: kind.subject,
      detail: kind.detail,
      createdAt: new Date(NOW - i * 11 * MINUTE - 30_000).toISOString(),
    };
  });
}

function seedApiClients(): ApiClient[] {
  const iso = (ms: number) => new Date(NOW - ms).toISOString();
  return [
    {
      id: "01JB8W7Q5Z",
      key: "hvc_8f3a1c9d2e7b",
      name: "Cartridge web",
      clientUri: "https://cartridge.games",
      clientIdUrl: "https://cartridge.games/client-metadata.json",
      scopes: "atproto transition:generic",
      rateLimitCapacity: 500,
      rateLimitRefill: 10,
      rateLimitEnabled: true,
      redirectUris: ["https://cartridge.games/oauth/callback"],
      type: "confidential",
      active: true,
      createdAt: iso(9 * DAY),
      builtin: false,
      spaceConsent: false,
    },
    {
      id: "01JB8W9A2K",
      key: "hvc_42d0aa71c3f5",
      name: "Cartridge iOS",
      clientUri: "https://cartridge.games/ios",
      clientIdUrl: "https://cartridge.games/ios/client-metadata.json",
      scopes: "atproto",
      rateLimitCapacity: null,
      rateLimitRefill: null,
      rateLimitEnabled: true,
      redirectUris: ["games.cartridge.ios:/oauth/callback"],
      type: "public",
      allowedOrigins: ["https://cartridge.games"],
      ownerDid: OWNERS[1]!.did,
      parentClientId: "01JB8W7Q5Z",
      active: true,
      createdAt: iso(6 * DAY),
      builtin: false,
      spaceConsent: true,
    },
    {
      id: "01JA0Q3M7T",
      key: "hvc_0c1e5b6f9a88",
      name: "Old importer",
      clientUri: "https://importer.example",
      clientIdUrl: "https://importer.example/client-metadata.json",
      scopes: "atproto",
      // A backfill tool, unlimited (HAP-460).
      rateLimitCapacity: null,
      rateLimitRefill: null,
      rateLimitEnabled: false,
      redirectUris: ["https://importer.example/callback"],
      type: "confidential",
      active: false,
      createdAt: iso(40 * DAY),
      builtin: false,
      spaceConsent: false,
    },
    {
      id: "builtin-hpy",
      key: "hvc_hpy",
      name: "hpy",
      clientUri: "https://happyview.dev",
      clientIdUrl: "https://happyview.dev/hpy/client-metadata.json",
      scopes: "atproto include:dev.happyview.adminFull",
      rateLimitCapacity: null,
      rateLimitRefill: null,
      active: true,
      createdAt: iso(1 * HOUR),
      builtin: true,
      spaceConsent: false,
    },
  ];
}

function seedDeadLetters(): DeadLetterDetail[] {
  const author = "did:plc:fxdanaaaaaaaaaaaaaaaaaaa";
  const records = Array.from({ length: 14 }, (_, i): DeadLetterDetail => {
    const rkey = `igdb-${428000 + i * 17}`;
    const collection = i % 4 === 3 ? `${NS}.platform` : `${NS}.game`;
    return {
      id: String(100 + i),
      lexicon: collection,
      uri: `at://${author}/${collection}/${rkey}`,
      did: author,
      collection,
      action: i % 3 === 0 ? "delete" : "create",
      error: i % 2 ? "script error: attempt to index a nil value (field 'name')" : "timeout: the script ran past 30s",
      attempts: 4,
      createdAt: new Date(NOW - (i + 1) * 3 * HOUR).toISOString(),
      resolvedAt: i >= 11 ? new Date(NOW - i * HOUR).toISOString() : undefined,
      pluginId: null,
      record: i % 3 === 0 ? null : { $type: collection, name: `Game ${i}`, slug: rkey, createdAt: new Date(NOW - 30 * DAY).toISOString() },
    };
  });
  return [
    ...records,
    {
      id: "200",
      lexicon: `${NS}.game`,
      uri: `at://did:plc:fxauthoraaaaaaaaaaaaaaaa/${NS}.game/igdb-9921`,
      did: "did:plc:fxauthoraaaaaaaaaaaaaaaa",
      collection: `${NS}.game`,
      action: "update",
      error: "script error: search index refused the document (413)",
      attempts: 3,
      createdAt: new Date(NOW - 50 * MINUTE).toISOString(),
      pluginId: "atmosphere-search",
      record: { $type: `${NS}.game`, name: "A very long game", summary: "…" },
    },
    {
      id: "201",
      lexicon: "label:com.example.moderation",
      uri: null,
      did: "did:plc:fxauthorbbbbbbbbbbbbbbbb",
      collection: "com.example.moderation",
      action: "label",
      error: "script error: unknown label value 'spam-ish'",
      attempts: 3,
      createdAt: new Date(NOW - 70 * MINUTE).toISOString(),
      pluginId: null,
      record: null,
    },
    {
      id: "202",
      lexicon: null,
      uri: null,
      did: "did:plc:fxauthorcccccccccccccccc",
      collection: null,
      action: "account:delete",
      error: "script error: db.delete failed: record locked",
      attempts: 3,
      createdAt: new Date(NOW - 95 * MINUTE).toISOString(),
      pluginId: null,
      record: null,
    },
  ].sort((a, b) => b.createdAt.localeCompare(a.createdAt));
}

function seedApiKeys(): AdminApiKey[] {
  const iso = (ms: number) => new Date(NOW - ms).toISOString();
  return [
    { id: "k1", name: "CI deploy", prefix: "hv_a1b2c3d4", permissions: ["lexicons:read", "lexicons:create", "backfill:create"], createdAt: iso(20 * DAY), lastUsedAt: iso(2 * HOUR), revokedAt: null },
    { id: "k2", name: "Metrics scraper", prefix: "hv_9f8e7d6c", permissions: ["metrics:read", "stats:read"], createdAt: iso(12 * DAY), lastUsedAt: iso(4 * MINUTE), revokedAt: null },
    { id: "k3", name: "Old laptop", prefix: "hv_00ffee11", permissions: ["lexicons:read"], createdAt: iso(60 * DAY), lastUsedAt: iso(40 * DAY), revokedAt: iso(30 * DAY) },
  ];
}

function metricsFor(scripts: ScriptDetail[], window: string): ScriptMetric[] {
  const scale = window === "1h" ? 1 / 24 : window === "7d" ? 7 : window === "30d" ? 30 : 1;
  return scripts
    .filter((s) => s.stats && s.stats.runs > 0)
    .map((s) => ({
      trigger: s.id,
      kind: s.trigger.startsWith("xrpc") ? s.trigger.replace(".", "_") : "record_event",
      layer: s.source === "project" ? "project" : "dashboard",
      runs: Math.max(1, Math.round(s.stats!.runs * scale)),
      failures: Math.round(s.stats!.failures * scale),
      p50Ms: s.stats!.meanMs,
      p95Ms: s.stats!.meanMs === null ? null : s.stats!.meanMs * 2.6,
      maxMs: s.stats!.meanMs === null ? null : s.stats!.meanMs * 9.1,
      peakMemoryBytes: s.stats!.peakMemoryBytes,
      outcomes: fixtureOutcomes(Math.max(1, Math.round(s.stats!.runs * scale)), Math.round(s.stats!.failures * scale)),
      guestMeanMs: s.stats!.meanMs === null ? null : s.stats!.meanMs * 0.55,
      hostMeanMs: s.stats!.meanMs === null ? null : s.stats!.meanMs * 0.3,
    }))
    .sort((a, b) => b.runs - a.runs);
}

/** A run count split into ok, errors, and the odd timeout. */
function fixtureOutcomes(runs: number, failures: number): Record<string, number> {
  const timeouts = Math.floor(failures / 3);
  return { ok: runs - failures, ...(failures - timeouts ? { runtime_error: failures - timeouts } : {}), ...(timeouts ? { timeout: timeouts } : {}) };
}

const STEP_MS: Record<MetricsStep, number> = { "1m": 60_000, "30m": 1_800_000, "1h": 3_600_000, "1d": 86_400_000 };
const WINDOW_MS: Record<MetricsWindow, number> = { "1h": 3_600_000, "24h": 86_400_000, "7d": 7 * 86_400_000, "30d": 30 * 86_400_000 };

/** A script's series, spread over the window with a daily swell, from its summary row. */
function seriesFor(row: ScriptMetric, window: MetricsWindow, step: MetricsStep): ScriptSeries {
  const width = STEP_MS[step];
  const end = Math.floor(NOW / width) * width;
  const count = Math.max(1, Math.round(WINDOW_MS[window] / width));
  const weights = Array.from({ length: count }, (_, i) => 1 + 0.6 * Math.sin((i / count) * Math.PI * 4));
  const sum = weights.reduce((a, b) => a + b, 0);
  const points = weights.map((w, i) => {
    const runs = Math.round((row.runs * w) / sum);
    const failures = Math.round(((row.runs - (row.outcomes.ok ?? row.runs)) * w) / sum);
    const scale = 0.8 + 0.4 * w;
    return {
      start: new Date(end - (count - 1 - i) * width).toISOString(),
      runs,
      outcomes: fixtureOutcomes(runs, Math.min(runs, failures)),
      p50Ms: runs && row.p50Ms !== null ? row.p50Ms * scale : null,
      p95Ms: runs && row.p95Ms !== null ? row.p95Ms * scale : null,
      maxMs: runs && row.maxMs !== null ? row.maxMs * scale : null,
    };
  });
  const mean = row.p50Ms;
  return {
    trigger: row.trigger,
    kind: row.kind,
    layers: [row.layer],
    step,
    retentionDays: window === "7d" || window === "30d" ? 30 : undefined,
    runs: row.runs,
    outcomes: row.outcomes,
    wallMs: { p50: row.p50Ms, p95: row.p95Ms, max: row.maxMs, mean },
    stages: {
      prepare: mean === null ? null : mean * 0.04,
      link: mean === null ? null : mean * 0.03,
      allocate: mean === null ? null : mean * 0.02,
      guest: row.guestMeanMs,
      host: row.hostMeanMs,
      settle: mean === null ? null : mean * 0.04,
      teardown: mean === null ? null : mean * 0.02,
    },
    hostImports: row.hostMeanMs === null ? [] : [
      { name: "happyview.db.query", calls: row.runs * 2, meanMs: row.hostMeanMs * 0.35 },
      { name: "internal.logging.info", calls: row.runs, meanMs: row.hostMeanMs * 0.1 },
    ],
    memoryPeak: { max: row.peakMemoryBytes, mean: row.peakMemoryBytes === null ? null : row.peakMemoryBytes * 0.7 },
    instructionsMean: row.kind === "xrpc_query" ? 18_400 : null,
    points,
  };
}

/** Cursor paging over a fixture list: the cursor is the next index. */
function pageOf<T>(list: T[], cursor: string | undefined, limit: number): { items: T[]; cursor?: string } {
  const start = cursor ? Number(cursor) : 0;
  if (!Number.isInteger(start) || start < 0) throw new AdminApiError("invalid", "That page link has expired.", { status: 400 });
  const items = list.slice(start, start + limit);
  return { items, cursor: start + limit < list.length ? String(start + limit) : undefined };
}

/** How far into a huge collection search looks. Enough to find something; it's a fixture. */
const SEARCH_WINDOW = 400;

/** `fresh`: an instance nobody has set up yet, with no identity and the telemetry question unanswered. */
/** `viewer` is the team member's DID the caller is, the super user when unset. */
export type FixtureOptions = { mode?: FixtureMode; latencyMs?: number; fresh?: boolean; viewer?: string };

export function createFixtureAdapter(options: FixtureOptions = {}): AdminApi {
  const knownLimits = new Map<string, PlanLimit>();
  const mode = options.mode ?? "normal";
  const latency = mode === "slow" ? 2500 : (options.latencyMs ?? 250);
  const lexicons = seedLexicons();
  const scripts = seedScripts();
  const services = seedServices();
  const deletedRecords = new Set<string>();
  const jobs = seedJobs();
  const schedules = seedSchedules();
  const failures = seedFailures();
  const clearedDetails = new Set<string>();
  const jobLogs = seedJobLogs();
  const events = seedEvents();
  const apiClients = seedApiClients();
  const extraEntries: ServiceEntry[] = [];
  const removedEntries = new Set<string>();
  const deadLetters = seedDeadLetters();
  /** HappyView refuses to retry a label's dead letter, and to re-index anything but a record's. */
  const deadLetterAction = (action: "retry" | "reindex" | "dismiss", id: string) => {
    const letter = deadLetters.find((d) => d.id === id);
    if (!letter) throw new AdminApiError("not-found", "No dead letter with that id.", { status: 404 });
    if (action === "retry" && letter.action === "label") throw new AdminApiError("invalid", "label-arrival dead letters can't be retried.", { status: 400 });
    if (action === "reindex" && (letter.action === "label" || !letter.lexicon)) throw new AdminApiError("invalid", "this dead letter has no record to fetch; retry instead.", { status: 400 });
    letter.resolvedAt = new Date().toISOString();
  };
  const apiKeys = seedApiKeys();
  // IGDB_SECRET was set under an earlier key, so this instance can't read it.
  const variables = new Map(
    ["MEILISEARCH_URL", "MEILISEARCH_KEY", "IGDB_CLIENT_ID", "IGDB_SECRET"].map((key, i) => [
      key,
      { updatedAt: new Date(NOW - (i + 2) * DAY).toISOString(), unreadable: key === "IGDB_SECRET" },
    ]),
  );
  // HAP-548: a network lexicon the project included, taken out from the dashboard.
  const removedFromProject: ProjectEdit[] = [
    {
      kind: "network_lexicon",
      id: "app.bsky.feed.repost",
      path: "happyview.toml",
      key: ["network_lexicons", "include"],
      at: new Date(NOW - 26 * HOUR).toISOString(),
      by: HAPPYPROTO.did,
      exists: false,
    },
  ];
  const labelers = new Map<string, { handle?: string; status: string; createdAt: string; updatedAt: string; cursor?: number | null; declared?: boolean }>([
    ["did:plc:ar7c4by46qjdydhdevvrndac", { handle: "moderation.bsky.app", status: "active", createdAt: new Date(NOW - 20 * DAY).toISOString(), updatedAt: new Date(NOW - HOUR).toISOString(), cursor: 88_120_431, declared: true }],
    ["did:plc:e4elbtctnfqocyfcml6h2lf7", { handle: "labels.gamesgamesgamesgames.games", status: "paused", createdAt: new Date(NOW - 8 * DAY).toISOString(), updatedAt: new Date(NOW - 2 * DAY).toISOString(), cursor: null }],
  ]);
  const spaces: Space[] = Array.from({ length: 7 }, (_, i) => ({
    id: `0b6c1f0e-${String(i).padStart(4, "0")}-4000-8000-00000000000${i}`,
    uri: `at://did:web:cartridge.happyview.dev/space/${i % 2 ? "games.gamesgamesgamesgames.club" : "games.gamesgamesgamesgames.party"}/${["main", "speedrun", "retro", "indie", "co-op", "puzzle", "racing"][i]}`,
    did: `did:plc:${fakeCid(900 + i).slice(-24)}`,
    authorityDid: "did:web:cartridge.happyview.dev",
    type: i % 2 ? "games.gamesgamesgamesgames.club" : "games.gamesgamesgamesgames.party",
    key: ["main", "speedrun", "retro", "indie", "co-op", "puzzle", "racing"][i]!,
    name: ["Main hall", "Speedrunners", "Retro corner", "Indie picks", null, "Puzzle club", "Racing league"][i] ?? null,
    description: i === 0 ? "Everyone who plays on Cartridge." : null,
    creatorDid: OWNERS[i % OWNERS.length]!.did,
    ...FIXTURE_SPACE_POLICIES[i]!,
    createdAt: new Date(NOW - (i + 1) * 2 * DAY).toISOString(),
    updatedAt: new Date(NOW - (i + 1) * HOUR).toISOString(),
  }));
  const membersCleared = new Set<string>();
  const membersOf = (space: Space) => (membersCleared.has(space.id) ? [] : OWNERS.slice(0, 2 + (spaces.indexOf(space) % 3)).map((o, j) => ({ did: o.did, read: true, write: j === 0 })));
  const spaceRecords = new Map(spaces.map((space, i) => [space.id, seedSpaceRecords(space, i)]));
  const grants: (AccessGrant & { revoked?: boolean })[] = [];
  const inspector = () => {
    const max = Number(settings.get("space_inspector_max_grant_minutes")?.value ?? 60) || 60;
    return { enabled: settings.get("feature.space_inspector_enabled")?.value !== "false", defaultMinutes: Math.min(60, max), maxMinutes: max };
  };
  const inspectorOn = () => {
    if (!inspector().enabled) throw new AdminApiError("forbidden", "The space inspector is turned off on this instance.", { status: 403, code: "SpaceInspectorDisabled" });
  };
  const spaceById = (id: string) => {
    const space = spaces.find((sp) => sp.id === id);
    if (!space) throw new AdminApiError("not-found", "Space not found", { status: 404 });
    return space;
  };
  const liveGrants = () => grants.filter((g) => !g.revoked && Date.parse(g.expiresAt) > Date.now());
  const grantRequired = () => new AdminApiError("forbidden", "Request access to this space or account before reading its contents", { status: 403, code: "SpaceAccessGrantRequired" });
  const spaceAccounts = (space: Space) => new Set([...membersOf(space).map((m) => m.did), ...spaceRecords.get(space.id)!.map((r) => r.did)]);
  const bareGrant = ({ revoked: _, ...grant }: AccessGrant & { revoked?: boolean }): AccessGrant => grant;

  const spaceIdentities = new Map<string, SpaceIdentity>();
  const spaceIdentityOf = (id: string): SpaceIdentity => {
    const space = spaces.find((sp) => sp.id === id);
    if (!space) throw new AdminApiError("not-found", "No space with that id.", { status: 404 });
    let found = spaceIdentities.get(id);
    if (!found) {
      const i = spaces.indexOf(space);
      found = {
        did: `did:plc:${fakeCid(900 + i).slice(-24)}`,
        rotationKeys: [
          { key: FIXTURE_HV_ROTATION_KEY, holder: "happyview" },
          { key: `did:key:zQ3sh${fakeCid(700 + i).slice(-40)}`, holder: "creator" },
        ],
        verificationMethods: { atproto: `did:key:zQ3sh${fakeCid(800 + i).slice(-40)}` },
        services: { atproto_pds: { type: "AtprotoPersonalDataServer", endpoint: "https://cartridge.happyview.dev" } },
        alsoKnownAs: [],
        headCid: fakeCid(600 + i),
        headCreatedAt: space.createdAt,
        happyviewCanSign: true,
        operations: [],
      };
      spaceIdentities.set(id, found);
    }
    return found;
  };

  const handoffs = new Map<string, SpaceHandoffStatus>();
  const handoffOf = (id: string): SpaceHandoffStatus => {
    const space = spaces.find((sp) => sp.id === id);
    if (!space) throw new AdminApiError("not-found", "No space with that id.", { status: 404 });
    let found = handoffs.get(id);
    if (!found) {
      const i = spaces.indexOf(space);
      const at = (minutes: number) => new Date(NOW - minutes * MINUTE).toISOString();
      const handoff = (over: Partial<SpaceHandoff>): SpaceHandoff => ({
        id: `ho-${i}`,
        kind: "space_did",
        targetPds: "https://pds.example.com",
        handle: `${space.key}.pds.example.com`,
        step: "created_account",
        state: "active",
        error: null,
        startedBy: OWNERS[1]!.did,
        switchedAt: null,
        watchUntil: null,
        createdAt: at(40),
        updatedAt: at(5),
        move: null,
        ...over,
      });
      found =
        i === 1
          ? { hosting: "handing_off", handoff: handoff({}) }
          : i === 2
            ? { hosting: "delegated", handoff: handoff({ state: "completed", step: "switched", createdAt: at(60 * 25), updatedAt: at(60 * 24), switchedAt: at(60 * 24), watchUntil: at(-60 * 24 * 6) }) }
            : i === 3
              ? {
                  hosting: "handing_off",
                  handoff: handoff({
                    kind: "user_authority",
                    targetPds: "https://bsky.social",
                    step: "imported_space",
                    move: { importStartedAt: at(30), importedAt: null, heldAt: at(20) },
                  }),
                }
              : i === 4
                ? {
                    hosting: "handing_off",
                    handoff: handoff({ kind: "user_authority", targetPds: "https://bsky.social", step: "frozen", move: { importStartedAt: null, importedAt: null, heldAt: null } }),
                  }
                : { hosting: "hosted", handoff: null };
      handoffs.set(id, found);
    }
    return found;
  };

  const clientSecrets = new Map<string, ClientSecret[]>([
    [
      "01JB8W7Q5Z",
      [
        { id: "sec-1", label: "production", createdAt: new Date(NOW - 9 * DAY).toISOString(), lastUsedAt: new Date(NOW - 4 * MINUTE).toISOString(), revokedAt: null },
        { id: "sec-2", label: "staging", createdAt: new Date(NOW - 5 * DAY).toISOString(), lastUsedAt: null, revokedAt: null },
        { id: "sec-0", label: "laptop", createdAt: new Date(NOW - 9 * DAY).toISOString(), lastUsedAt: new Date(NOW - 8 * DAY).toISOString(), revokedAt: new Date(NOW - 7 * DAY).toISOString() },
      ],
    ],
  ]);
  const signingKeys = new Map<string, OAuthKey[]>([
    [
      "01JB8W7Q5Z",
      [
        { kid: "c7d1e5a0-4b2f-4e8a-9c3d-6f1b2a7e8d90", status: "current", createdAt: new Date(NOW - 20 * DAY).toISOString(), activatesAt: null, sessionCount: 212 },
        { kid: "5a9f3c2e-1d7b-4a6c-8e0f-2b4d6c8a1e3f", status: "retiring", createdAt: new Date(NOW - 90 * DAY).toISOString(), activatesAt: null, sessionCount: 9 },
      ],
    ],
  ]);
  const jwksUri = (clientId: string) => `https://cartridge.happyview.dev/oauth/clients/${clientId}/jwks.json`;
  const clientNamed = (id: string) => {
    const client = apiClients.find((c) => c.id === id);
    if (!client) throw new AdminApiError("not-found", `api client '${id}' not found`, { status: 404 });
    if (client.builtin) throw new AdminApiError("forbidden", "HappyView's built-in client can't be changed.", { status: 403 });
    return client;
  };
  const keysOf = (id: string) => {
    const keys = signingKeys.get(id) ?? [];
    signingKeys.set(id, keys);
    return keys;
  };
  const newKey = (status: "pending" | "current"): OAuthKey => ({
    kid: crypto.randomUUID(),
    status,
    createdAt: new Date().toISOString(),
    activatesAt: status === "pending" ? new Date(Date.now() + 75 * MINUTE).toISOString() : null,
    sessionCount: 0,
  });

  const oauthKeys: OAuthKey[] = [
    { kid: "f0c3a1e2-6d4b-4c1a-9e2f-3b8d7a6c5e41", status: "current", createdAt: new Date(NOW - 30 * DAY).toISOString(), activatesAt: null, sessionCount: 128 },
    { kid: "8b41d0aa-2f7e-4b9c-8a3d-1e6f5c4b3a29", status: "retiring", createdAt: new Date(NOW - 120 * DAY).toISOString(), activatesAt: null, sessionCount: 37 },
    { kid: "3c9e7b12-a4d6-4f8e-b1c2-9d0e8f7a6b53", status: "revoked", createdAt: new Date(NOW - 200 * DAY).toISOString(), activatesAt: null, sessionCount: 4 },
  ];
  const domains: InstanceDomain[] = [
    { id: "d-1", url: "https://cartridge.happyview.dev", primary: true, createdAt: new Date(NOW - 60 * DAY).toISOString(), updatedAt: new Date(NOW - 60 * DAY).toISOString() },
    { id: "d-2", url: "https://api.cartridge.games", primary: false, createdAt: new Date(NOW - 12 * DAY).toISOString(), updatedAt: new Date(NOW - 12 * DAY).toISOString() },
  ];
  const linkedRepos: LinkedRepo[] = [
    {
      id: "lr-1",
      did: "did:plc:partnerabc123",
      handle: "speedrun.cartridge.games",
      reason: "Mirror leaderboard runs",
      scopes: `atproto repo:${NS}.run?action=create&action=update`,
      status: "active",
      lastError: null,
      lastRefreshedAt: new Date(NOW - 2 * HOUR).toISOString(),
      authorizedAt: new Date(NOW - 9 * DAY).toISOString(),
      createdBy: HAPPYPROTO.did,
      createdAt: new Date(NOW - 9 * DAY).toISOString(),
    },
    {
      id: "lr-2",
      did: null,
      handle: null,
      reason: "Publish reviews from partner studios",
      scopes: `atproto repo:${NS}.review?action=create`,
      status: "pending",
      lastError: null,
      lastRefreshedAt: null,
      authorizedAt: null,
      createdBy: HAPPYPROTO.did,
      createdAt: new Date(NOW - DAY).toISOString(),
    },
    {
      id: "lr-3",
      did: "did:plc:retrohub0000",
      handle: "retro.example.com",
      reason: null,
      scopes: `atproto repo:${NS}.game?action=update`,
      status: "needs_reauth",
      lastError: "The PDS refused the refresh token.",
      lastRefreshedAt: new Date(NOW - 3 * DAY).toISOString(),
      authorizedAt: new Date(NOW - 40 * DAY).toISOString(),
      createdBy: HAPPYPROTO.did,
      createdAt: new Date(NOW - 40 * DAY).toISOString(),
    },
  ];
  const invites = new Map<string, LinkedRepoInvite[]>([["lr-2", [{ id: "a5e55c20844abe8068d142a815c6730d4e4ae73309c145dc1c5b451d9e7e45c8", expiresAt: new Date(NOW + 5 * DAY).toISOString() }]]]);
  const settings = new Map<string, InstanceSetting>(
    (
      [
        ["app_name", "Cartridge", "database"],
        ["client_uri", "https://cartridge.games", "database"],
        ["logo_uri", "https://cartridge.games/logo.png", "env"],
        ["tos_uri", "https://cartridge.games/terms", "database"],
        ["policy_uri", "https://cartridge.games/privacy", "database"],
        ["backfill_concurrent_pds", "10", "env"],
        ["backfill_concurrent_dids_per_pds", "3", "env"],
        ["backfill_concurrent_resolution", "100", "env"],
        ["backfill_retention_days", "28", "project"],
        ["script_metrics_enabled", "true", "env"],
        ["verbose_event_logging", "false", "database"],
        ["event_log_retention_days", "30", "env"],
        ["feature.spaces_enabled", "true", "database"],
        ["log_retention_days", "7", "platform"],
        ["space_handoff.rotation_keys", "admin", "database"],
        ["space_handoff.migrate", "admin", "database"],
      ] as const
    ).map(([key, value, source]) => [key, { key, value, source }]),
  );
  let vacuumRequestedAt: string | null = null;
  const release = (version: string, daysAgo: number, notes: string | null, state = "active", installable = true) => ({
    version,
    publishedAt: new Date(NOW - daysAgo * DAY).toISOString(),
    notes,
    state,
    reason: null,
    installable,
  });
  const operatorHosts = new Map<string, string[]>([["steam", ["api.steampowered.com"]]]);
  const pluginSettings = new Map<string, PluginSettings>([
    [
      "atmosphere-search",
      {
        definitions: [
          { key: "index_name", name: "Index name", description: "Where documents are written.", type: "string", default: "records" },
          { key: "include_deleted", name: "Include deleted records", description: null, type: "bool", default: false },
          { key: "batch_size", name: "Batch size", description: "Documents sent per request.", type: "number", default: 100, min: 1, max: 1000 },
          { key: "collections", name: "Collections", description: "Only these are indexed. Leave empty for all.", type: "list", default: [] },
          { key: "ranking", name: "Ranking", description: null, type: "enum", options: ["relevance", "recency"], default: "relevance" },
        ],
        stored: { batch_size: 250 },
      },
    ],
  ]);
  const catalogue: CataloguePlugin[] = [
    {
      id: "happyview-lua",
      publisherDid: HAPPYPROTO.did,
      name: "Lua",
      description: "Run scripts written in Lua.",
      type: "interpreter",
      latestVersion: "1.0.0-alpha.10",
      channels: { latest: { version: "1.0.0-alpha.10", state: "active", installable: true }, beta: { version: "1.0.0-beta.1", state: "active", installable: true } },
      lifecycleState: "active",
      official: true,
      releases: [release("1.0.0-beta.1", 2, "First beta: faster table access."), release("1.0.0-alpha.10", 6, "Fixes string.format with %q."), release("1.0.0-alpha.9", 20, null)],
      sections: { description: "The Lua interpreter for HappyView scripts." },
    },
    {
      id: "steam",
      publisherDid: "did:plc:steampublisher00",
      name: "Steam",
      description: "Sign in with Steam.",
      type: "auth",
      latestVersion: "1.2.0",
      channels: { latest: { version: "1.2.0", state: "active", installable: true } },
      lifecycleState: "active",
      official: false,
      releases: [release("1.2.0", 15, "Adds avatar sync.")],
      sections: {},
    },
    {
      id: "meilisearch",
      publisherDid: HAPPYPROTO.did,
      name: "Meilisearch",
      description: "Index records into Meilisearch from scripts.",
      type: "library",
      latestVersion: "0.3.1",
      channels: { latest: { version: "0.3.1", state: "deprecated", installable: true } },
      lifecycleState: "active",
      official: true,
      releases: [release("0.3.1", 40, null, "deprecated")],
      sections: {},
    },
  ];
  const installed: InstalledPlugin[] = [
    {
      id: "webhook-relay",
      name: "Webhook relay",
      version: "0.3.0",
      description: "Forward record events to a webhook.",
      type: "library",
      namespace: "relay",
      source: "url",
      url: RELAY_MANIFEST,
      iconUrl: null,
      bannerUrl: null,
      sha256: "12".repeat(32),
      loaded: true,
      beyondConsent: ["network:request", "records:read"],
      recordScripts: [],
      requiredSecrets: [],
      secretsConfigured: true,
      loadedAt: new Date(NOW - 5 * DAY).toISOString(),
      updateAvailable: false,
      latestVersion: null,
      latestInstallable: true,
      pendingReleases: [],
      registry: null,
      dependencies: [],
      allowedHosts: [],
      capabilities: { declared: [{ name: "log", risk: "low", description: "Write to the event log." }], requiredByImports: [], undeclared: [] },
      lexicons: [],
      droppedLexicons: [],
      shippedLexicons: [],
      hooks: [
        { name: "before_send", description: "Change a payload, or drop it, before it goes to the webhook." },
        { name: "on_failure", description: null },
      ],
    },
    {
      id: "happyview-lua",
      name: "Lua",
      version: "1.0.0-alpha.9",
      description: "Run scripts written in Lua.",
      type: "interpreter",
      // HappyView sends a namespace only for a library (#88 re-review).
      namespace: null,
      source: "url",
      url: null,
      iconUrl: null,
      bannerUrl: null,
      sha256: null,
      loaded: true,
      beyondConsent: [],
      recordScripts: [],
      requiredSecrets: [],
      secretsConfigured: true,
      loadedAt: new Date(NOW - 3 * DAY).toISOString(),
      updateAvailable: true,
      latestVersion: "1.0.0-alpha.10",
      latestInstallable: true,
      pendingReleases: [release("1.0.0-alpha.10", 6, "Fixes string.format with %q.")],
      registry: { did: HAPPYPROTO.did, name: "happyview-lua", channel: "latest", installedState: "active", installedReason: null, channelState: "active", unresolved: false },
      dependencies: [],
      allowedHosts: [],
      capabilities: { declared: [{ name: "log", risk: "low", description: "Write to the event log." }], requiredByImports: [], undeclared: [] },
      lexicons: [],
      droppedLexicons: [],
      shippedLexicons: [],
      hooks: [],
    },
    {
      id: "steam",
      name: "Steam",
      version: "1.2.0",
      description: "Sign in with Steam.",
      type: "auth",
      namespace: "steam",
      source: "url",
      url: null,
      iconUrl: null,
      bannerUrl: null,
      sha256: null,
      loaded: true,
      beyondConsent: [],
      recordScripts: [],
      requiredSecrets: [{ key: "STEAM_API_KEY", name: "Steam API key", description: "From your Steam developer account." }],
      secretsConfigured: false,
      loadedAt: new Date(NOW - 10 * DAY).toISOString(),
      updateAvailable: false,
      latestVersion: "1.2.0",
      latestInstallable: true,
      pendingReleases: [],
      registry: { did: "did:plc:steampublisher00", name: "steam", channel: "latest", installedState: "active", installedReason: null, channelState: "active", unresolved: false },
      dependencies: [],
      // The manifest's list: a network:request:defined plugin declares none; the operator's are below.
      allowedHosts: [],
      capabilities: {
        declared: [
          { name: "network:request:defined", risk: "medium", description: "Make HTTP requests to the hosts you allow." },
          { name: "secrets:read", risk: "high", description: "Read its own secrets." },
        ],
        requiredByImports: [],
        undeclared: [],
      },
      lexicons: ["com.example.steam.game"],
      droppedLexicons: [],
      shippedLexicons: [{ id: "com.example.steam.game", type: "record", status: "owned", indexes: true, backfills: false }],
      hooks: [],
    },
    {
      id: "atmosphere-search",
      name: "Atmosphere search",
      version: "2.1.0",
      description: "Full-text search over indexed records.",
      iconUrl: null,
      bannerUrl: null,
      type: "library",
      namespace: "search",
      source: "url",
      url: SEARCH_MANIFEST,
      sha256: "34".repeat(32),
      loaded: true,
      beyondConsent: [],
      recordScripts: [],
      requiredSecrets: [],
      secretsConfigured: true,
      loadedAt: new Date(NOW - 2 * DAY).toISOString(),
      updateAvailable: false,
      latestVersion: null,
      latestInstallable: true,
      pendingReleases: [],
      registry: null,
      dependencies: [],
      allowedHosts: [],
      capabilities: { declared: [{ name: "log", risk: "low", description: "Write to the event log." }], requiredByImports: [], undeclared: [] },
      lexicons: ["com.example.search.doc"],
      droppedLexicons: ["com.example.search.legacyDoc"],
      shippedLexicons: [{ id: "com.example.search.doc", type: "record", status: "owned", indexes: true, backfills: false }],
      hooks: [],
    },
    {
      id: "moderation-queue",
      name: "Moderation queue",
      version: "0.2.0",
      description: "Hold new posts for review.",
      iconUrl: null,
      bannerUrl: null,
      type: "library",
      namespace: "modq",
      source: "url",
      url: MODQ_MANIFEST,
      sha256: "56".repeat(32),
      loaded: false,
      beyondConsent: ["network:request"],
      recordScripts: ["app.bsky.feed.post"],
      requiredSecrets: [],
      secretsConfigured: true,
      loadedAt: null,
      updateAvailable: false,
      latestVersion: null,
      latestInstallable: true,
      pendingReleases: [],
      registry: null,
      dependencies: [],
      allowedHosts: [],
      capabilities: {
        declared: [
          { name: "log", risk: "low", description: "Write to the event log." },
          { name: "record_scripts:named", risk: "high", description: "Run its own script on record events.", collections: ["app.bsky.feed.post"] },
        ],
        requiredByImports: [],
        undeclared: [],
      },
      lexicons: [],
      droppedLexicons: [],
      shippedLexicons: [],
      hooks: [],
    },
  ];
  const permissionCatalog = () =>
    (
      [
        ["Lexicons", [["lexicons:read", "Read lexicons", "See lexicons and their settings"], ["lexicons:create", "Create lexicons", "Upload lexicon schemas"], ["lexicons:delete", "Delete lexicons", "Remove lexicons"], ["lexicons:publish", "Publish lexicons", "Publish lexicons and change publishing rules"]]],
        ["Records", [["records:read", "Read records", "Browse indexed records"], ["records:delete", "Delete records", "Delete indexed records"], ["records:delete-collection", "Delete collections", "Delete every record in a collection"]]],
        ["Scripts", [["scripts:read", "Read scripts", "See scripts and their sources"], ["scripts:manage", "Manage scripts", "Add, change and delete scripts"], ["script-variables:read", "Read variables", "See which script variables are set"], ["script-variables:create", "Set variables", "Set script variables"], ["script-variables:delete", "Delete variables", "Delete script variables"]]],
        ["Backfill and jobs", [["backfill:read", "Read backfills", "See backfill jobs"], ["backfill:create", "Start backfills", "Start backfill jobs"], ["jobs:read", "Read jobs", "See background jobs"]]],
        ["API", [["api-keys:read", "Read API keys", "See API keys"], ["api-keys:create", "Create API keys", "Create API keys"], ["api-keys:delete", "Revoke API keys", "Revoke API keys"], ["api-clients:view", "See API clients", "See API clients"], ["api-clients:create", "Register API clients", "Register API clients"], ["api-clients:edit", "Change API clients", "Change and disable API clients"], ["api-clients:delete", "Delete API clients", "Delete API clients"]]],
        ["Labelers", [["labelers:read", "Read labelers", "See labeler subscriptions"], ["labelers:create", "Add labelers", "Subscribe to and pause labelers"], ["labelers:delete", "Remove labelers", "Unsubscribe from labelers"]]],
        ["Users", [["users:read", "Read users", "See the team"], ["users:create", "Add users", "Add team members"], ["users:update", "Change users", "Change members' permissions"], ["users:delete", "Remove users", "Remove team members"]]],
        ["Instance", [["stats:read", "Read stats", "See record counts"], ["metrics:read", "Read metrics", "See script and ingest metrics"], ["events:read", "Read events", "See the event log"], ["settings:manage", "Manage settings", "Change instance settings"]]],
      ] as const
    ).flatMap(([category, rows]) => rows.map(([key, name, description]) => ({ key, name, description, category })));
  const team = [
    { id: "u1", did: HAPPYPROTO.did, handle: HAPPYPROTO.handle as string | undefined, isSuper: true, permissions: ["*"], createdAt: new Date(NOW - 30 * DAY).toISOString(), lastUsedAt: new Date(NOW - 5 * MINUTE).toISOString() as string | null },
    { id: "u2", did: "did:plc:fxdanaaaaaaaaaaaaaaaaaaa", handle: "dana.test", isSuper: false, permissions: ["lexicons:read", "lexicons:create", "records:read", "scripts:read", "scripts:manage"], createdAt: new Date(NOW - 12 * DAY).toISOString(), lastUsedAt: new Date(NOW - 2 * DAY).toISOString() },
    { id: "u3", did: "did:plc:fxerinaaaaaaaaaaaaaaaaaa", handle: "erin.test", isSuper: false, permissions: ["stats:read", "events:read", "dead-letters:read"], createdAt: new Date(NOW - 3 * DAY).toISOString(), lastUsedAt: null },
  ];
  let proxy: { mode: string; nsids: string[]; routing: string } = { mode: "allowlist", nsids: ["app.bsky.*", "games.gamesgamesgamesgames.*"], routing: "authority" };
  const rules: { id: string; pattern: string; targetKind: "instance" | "linked_repo"; linkedRepoId: string | null; autoPublish: boolean }[] = [
    { id: "r1", pattern: `${NS}.*`, targetKind: "linked_repo", linkedRepoId: "lr-1", autoPublish: true },
    { id: "r2", pattern: "*", targetKind: "instance", linkedRepoId: null, autoPublish: false },
  ];
  const publishTargets = () => [
    { kind: "instance", linkedRepoId: null, did: null, handle: null, available: false, reason: "The instance has no service identity yet.", canUnpublish: false },
    ...linkedRepos.map((r) => ({
      kind: "linked_repo",
      linkedRepoId: r.id,
      did: r.did,
      handle: r.handle,
      available: r.status === "active",
      reason: r.status === "active" ? null : "Not authorized yet.",
      canUnpublish: r.status === "active" && /action=delete|transition:generic/.test(r.scopes),
    })),
  ];
  const orphans: OrphanedPublication[] = [{ nsid: `${NS}.retired`, did: "did:plc:partnerabc123" }];
  const targetFor = (kind: string, linkedRepoId: string | null) =>
    publishTargets().find((t) => t.kind === kind && (kind === "instance" || t.linkedRepoId === linkedRepoId)) ?? {
      kind,
      linkedRepoId,
      did: null,
      handle: null,
      available: false,
      reason: "That linked repo was removed.",
      canUnpublish: false,
    };
  const ruleCovers = (pattern: string, nsid: string) => pattern === "*" || pattern === nsid || (pattern.endsWith(".*") && nsid.startsWith(pattern.slice(0, -1)));

  const wait = () => new Promise<void>((resolve) => setTimeout(resolve, latency));

  async function read<T>(fn: () => T): Promise<T> {
    await wait();
    if (mode === "error") throw new AdminApiError("network", "The instance didn't answer.");
    if (mode === "forbidden") throw new AdminApiError("forbidden", "You're not an admin of this instance.", { status: 403 });
    return fn();
  }

  async function write<T>(fn: () => T): Promise<T> {
    await wait();
    if (mode === "forbidden") throw new AdminApiError("forbidden", "You're not an admin of this instance.", { status: 403 });
    return fn();
  }

  function putScript(input: ScriptInput) {
    const { trigger, nsid } = splitScriptId(input.id);
    if (!trigger || !nsid) throw new AdminApiError("invalid", "A script id is a trigger and an NSID, such as record.create:com.example.post.", { status: 400 });
    if (!input.body.trim()) throw new AdminApiError("invalid", "A script needs a body.", { status: 400 });
    if ((input.description ?? "").length > 300) throw new AdminApiError("invalid", "Keep the description to 300 characters.", { status: 400 });
    const existing = scripts.find((sc) => sc.id === input.id);
    if (existing?.source === "project" && existing.locked !== false) throw new AdminApiError("invalid", `Defined in ${existing.path}. Change it there.`, { status: 409 });
    if (existing?.source === "project" && existing.language !== input.language) {
      throw new AdminApiError("invalid", `script_type must stay ${existing.language}, the file's language.`, { status: 400 });
    }
    const row = {
      id: input.id,
      trigger,
      nsid,
      language: input.language,
      description: input.description || undefined,
      body: input.body,
      source: existing?.source ?? ("manual" as const),
      path: existing?.path,
      locked: existing?.locked,
      // An edit that changes nothing stores nothing (HAP-548).
      editedSinceDeploy:
        existing?.source !== "project"
          ? null
          : existing.body === input.body && (existing.description ?? "") === (input.description ?? "")
            ? existing.editedSinceDeploy
            : { at: new Date().toISOString(), by: HAPPYPROTO.did },
      updatedAt: new Date().toISOString(),
      runnable: true,
      stats: existing?.stats ?? { window: "24h" as const, runs: 0, meanMs: null, peakMemoryBytes: null, failures: 0 },
    };
    if (existing) Object.assign(existing, row);
    else scripts.push(row);
  }

  const visible = () => (mode === "empty" ? [] : lexicons);
  const visibleScripts = () => (mode === "empty" ? [] : scripts);

  function find(nsid: string): FixtureLexicon {
    const lexicon = visible().find((l) => l.nsid === nsid);
    if (!lexicon) throw new AdminApiError("not-found", `No lexicon ${nsid} on this instance.`, { status: 404 });
    return lexicon;
  }

  const resolutionOf = (lexicon: FixtureLexicon): Resolution => {
    const domain = nsidAuthority(lexicon.nsid);
    const expected = lexicon.authorityDid ? `did=${lexicon.authorityDid}` : null;
    const covers = visible().filter((l) => l.source !== "network" && l.source !== "plugin" && nsidAuthority(l.nsid) === domain).length || 1;
    return { name: `_lexicon.${domain}`, expected, found: expected, covers };
  };

  const liveCount = (lexicon: FixtureLexicon) =>
    lexicon.recordCount === undefined ? undefined : lexicon.recordCount - [...deletedRecords].filter((uri) => uri.includes(`/${lexicon.nsid}/`)).length;

  function summarize(lexicon: FixtureLexicon): LexiconSummary {
    const slots = handlerSlots(lexicon.type);
    const set = slots.filter((slot) => scripts.some((s) => s.id === scriptId(slot.trigger, lexicon.nsid))).length;
    const main = (lexicon.json.defs as Record<string, { description?: string }> | undefined)?.main;
    const count = liveCount(lexicon);
    return {
      nsid: lexicon.nsid,
      type: lexicon.type,
      source: lexicon.source,
      description: main?.description,
      authority: { domain: nsidAuthority(lexicon.nsid), did: lexicon.authorityDid, handle: lexicon.authorityHandle },
      recordCount: count,
      handlers: { set, total: slots.length },
      publication: lexicon.publication,
      createdAt: lexicon.createdAt,
      updatedAt: lexicon.updatedAt,
      path: lexicon.path,
      revision: lexicon.revision,
      locked: lexicon.locked,
      editedSinceDeploy: lexicon.editedSinceDeploy ?? null,
      plugin: lexicon.plugin,
      backfill: lexicon.type === "record" ? (lexicon.backfill ?? true) : undefined,
      lastFetchedAt: lexicon.lastFetchedAt,
      authorityDid: lexicon.source === "network" ? (lexicon.authorityDid ?? undefined) : undefined,
    };
  }

  function summarizeScript(script: FixtureScript): ScriptSummary {
    const { body: _body, ...summary } = script;
    return summary;
  }

  function recordsOf(lexicon: FixtureLexicon, query: RecordQuery): RecordPage {
    const total = lexicon.recordCount ?? 0;
    const limit = Math.min(Math.max(query.limit ?? 25, 1), 100);
    // HAP-623's filters, as the instance applies them (happyview#611), over the same window as search.
    if (filtersRecords(query)) {
      const matches: IndexedRecord[] = [];
      const start = query.cursor ? Number(query.cursor) : 0;
      const window = Math.min(total, SEARCH_WINDOW);
      const order = query.dir === "asc" ? (n: number) => window - 1 - n : (n: number) => n;
      let i = start;
      while (i < window && matches.length < limit) {
        const record = recordAt(lexicon, order(i));
        i++;
        if (!deletedRecords.has(record.uri) && recordMatches(record, query)) matches.push(record);
      }
      return { records: matches, cursor: i < window ? String(i) : undefined };
    }
    const search = query.search?.trim().toLowerCase();
    if (search) {
      const matches: IndexedRecord[] = [];
      for (let i = 0; i < Math.min(total, SEARCH_WINDOW) && matches.length < limit; i++) {
        const record = recordAt(lexicon, i);
        if (deletedRecords.has(record.uri)) continue;
        if (
          record.uri.toLowerCase() === search ||
          record.did.toLowerCase() === search ||
          record.handle?.toLowerCase() === search.replace(/^@/, "") ||
          record.rkey.toLowerCase() === search
        ) {
          matches.push(record);
        }
      }
      return { records: matches };
    }
    const start = query.cursor ? Number(query.cursor) : 0;
    if (!Number.isInteger(start) || start < 0) throw new AdminApiError("invalid", "That page link has expired.", { status: 400 });
    const records: IndexedRecord[] = [];
    let i = start;
    while (records.length < limit && i < total) {
      const record = recordAt(lexicon, i);
      i++;
      if (!deletedRecords.has(record.uri)) records.push(record);
    }
    return { records, cursor: i < total ? String(i) : undefined };
  }

  const currentEntries = () => [...new Map([...services.values(), extraEntries].flat().map((e) => [e.id, e])).values()].filter((e) => !removedEntries.has(e.id));
  let identity: ServiceIdentity = options.fresh
    ? { mode: "not_exposed", did: null, attachedAccountDid: null, setupComplete: false, updatedAt: null }
    : { mode: "did_web", did: "did:web:cartridge.happyview.dev", attachedAccountDid: null, setupComplete: true, updatedAt: new Date(NOW - 9 * DAY).toISOString() };
  // A fresh instance has no identity until a mode is chosen.
  let untouched = options.fresh === true;
  const telemetry: TelemetrySettings = {
    mode: "off",
    contact: null,
    lexiconNames: false,
    lexiconStructure: false,
    lexiconDocuments: false,
    collectorUrl: "https://telemetry.happyview.dev",
    prompted: !options.fresh,
    managed: false,
  };
  let plcListed = false;
  const methods: VerificationMethod[] = [
    { id: "vm1", fragment: "#attestation", keyType: "Multikey", publicKey: "zDnaerDaTF5BXEavCrfRZEk316dpbLsfPDZ3WJ5hRTPFU2169", createdAt: new Date(NOW - 9 * DAY).toISOString() },
    { id: "vm2", fragment: "#atproto_space", keyType: "Multikey", publicKey: "zDnaeSpaceSpaceSpaceSpaceSpaceSpaceSpaceSpace12", createdAt: new Date(NOW - 5 * DAY).toISOString() },
  ];
  // hv#623: the domain the did:web uses; null is a did:web from before, following the request's domain.
  let webChosen: string | null = null;
  const webHosts = () => domains.map((d) => ({ host: new URL(d.url).host, primary: d.primary })).sort((a, b) => Number(b.primary) - Number(a.primary));
  // A domain added but not yet pointed at the instance (the fixture's second one), to show a failed check.
  const webReaches = (host: string) => (host === "api.cartridge.games" ? `${host} doesn't reach this instance yet (could not connect; check its DNS and certificate).` : null);
  let attachSignedIn = false;
  let attachCodeSent = false;
  const attachStates = new Set<string>();
  let attachCount = 0;
  const incomplete = () => {
    if (identity.setupComplete) throw new AdminApiError("forbidden", "setup is already complete", { status: 403 });
  };

  return {
    capabilities: { recordSearch: true, ruleEdits: true, rateLimitToggle: true, patchRequests: true, domainWrites: true, ownerTransfer: true, spaceConsent: true, rateLimitOff: true, identityModes: true, spaceIdentity: true },

    listLexicons: () => read(() => visible().map(summarize)),

    // HappyView's paged list (happyview#610), as the instance does it: a cursor only when paged.
    listLexiconPage: (query) =>
      read(() => {
        const q = query.q?.trim().toLowerCase();
        const key = (l: LexiconSummary): string | number | undefined =>
          query.sort === "type" ? l.type : query.sort === "layer" ? l.source : query.sort === "created_at" ? l.createdAt : query.sort === "updated_at" ? l.updatedAt : query.sort === "record_count" ? l.recordCount : l.nsid;
        let rows = visible()
          .map(summarize)
          .filter((l) => !q || l.nsid.toLowerCase().includes(q) || Boolean(l.description?.toLowerCase().includes(q)))
          .filter((l) => !query.type || l.type === query.type)
          .filter((l) => !query.layer || l.source === query.layer);
        if (query.sort || query.dir) {
          rows = rows.sort((a, b) => {
            const x = key(a), y = key(b);
            if (x === y) return a.nsid.localeCompare(b.nsid);
            if (x === undefined) return 1;
            if (y === undefined) return -1;
            const order = x < y ? -1 : 1;
            return query.dir === "desc" ? -order : order;
          });
        }
        if (query.limit === undefined && !query.cursor) return { lexicons: rows, cursor: null };
        const start = query.cursor ? Number(query.cursor) : 0;
        const end = start + (query.limit ?? 500);
        return { lexicons: rows.slice(start, end), cursor: end < rows.length ? String(end) : null };
      }),

    getLexicon: (nsid) =>
      read((): LexiconDetail => {
        const lexicon = find(nsid);
        const summary = summarize(lexicon);
        const expected = lexicon.authorityDid ? `did=${lexicon.authorityDid}` : null;
        return {
          ...summary,
          json: structuredClone(lexicon.json),
          settings: { ...lexicon.settings },
          handlerSlots: handlerSlots(lexicon.type).map((slot) => {
            const id = scriptId(slot.trigger, lexicon.nsid);
            const script = scripts.find((s) => s.id === id);
            return { trigger: slot.trigger, scriptId: id, script: script && summarizeScript(script) };
          }),
          resolution: lexicon.source === "network" ? undefined : { ...resolutionOf(lexicon), found: expected },
        };
      }),

    checkLexiconDns: (nsid) => read(() => resolutionOf(find(nsid))),

    saveLexicon: (json, options = {}) =>
      write((): SaveResult => {
        const issues: ValidationIssue[] = validateLexicon(json);
        if (issues.some((issue) => issue.severity === "error")) {
          throw new AdminApiError("invalid", "The lexicon is not valid.", { issues, status: 400 });
        }
        const doc = json as { id: string; defs: { main?: { type?: string } } };
        const existing = lexicons.find((l) => l.nsid === doc.id);
        if (existing && options.create) {
          throw new AdminApiError("invalid", `${doc.id} already exists. Open it from the list to edit it.`, {
            issues: [{ path: "id", message: "A lexicon with this NSID already exists.", severity: "error" }],
            status: 409,
          });
        }
        if (existing) {
          if (existing.source === "network" || (existing.source === "project" && existing.locked !== false)) {
            throw new AdminApiError("invalid", "This lexicon can't be edited here.", { status: 409 });
          }
          if (existing.source === "project" && JSON.stringify(existing.json) === JSON.stringify(doc)) return { nsid: doc.id, revision: existing.revision ?? 1, issues };
          if (existing.source === "project") existing.editedSinceDeploy = { at: new Date().toISOString(), by: HAPPYPROTO.did };
          existing.json = structuredClone(doc) as Record<string, unknown>;
          existing.revision = (existing.revision ?? 0) + 1;
          existing.updatedAt = new Date().toISOString();
          if (existing.publication?.status === "current") existing.publication = { ...existing.publication, status: "outdated" };
          return { nsid: doc.id, revision: existing.revision, issues };
        }
        const type = (doc.defs.main?.type as LexiconType | undefined) ?? "definitions";
        const now = new Date().toISOString();
        lexicons.push({
          nsid: doc.id,
          type,
          source: "manual",
          json: structuredClone(doc) as Record<string, unknown>,
          recordCount: type === "record" ? 0 : undefined,
          createdAt: now,
          updatedAt: now,
          revision: 1,
          settings: type === "record"
            ? { indexed: options.indexed ?? true, defaultTokenCost: 3, autoPublish: null }
            : { tokenCost: null, defaultTokenCost: 3, autoPublish: null },
          authorityDid: null,
          backfill: options.backfill ?? true,
        });
        let backfillJobId: string | null = null;
        if (type === "record" && options.indexed !== false && options.backfill !== false) {
          backfillJobId = `backfill-${Date.now()}`;
          jobs.unshift({ id: backfillJobId, type: "happyview.backfill", status: "running", input: { collection: doc.id }, progress: null, result: null, error: null, createdBy: HAPPYPROTO.did, attempt: 1, createdAt: now, startedAt: now, completedAt: null });
        }
        return { nsid: doc.id, revision: 1, issues, backfillJobId };
      }),

    publishLexicon: (nsid) =>
      write(() => {
        const lexicon = find(nsid);
        if (!lexicon.publication || lexicon.publication.status === "no_rule") {
          return { ok: false as const, error: "No publishing rule matches this lexicon." };
        }
        const publishedAt = new Date().toISOString();
        lexicon.publication = { ...lexicon.publication, status: "current", publishedAt, lastError: undefined, publishedTo: undefined };
        return { ok: true as const, publishedAt };
      }),

    deleteLexicon: (nsid, source, options = {}) =>
      write(() => {
        const index = lexicons.findIndex((l) => l.nsid === nsid);
        if (index === -1) throw new AdminApiError("not-found", `No lexicon ${nsid} on this instance.`, { status: 404 });
        const lexicon = lexicons[index]!;
        if (lexicon.plugin) throw new AdminApiError("invalid", `'${nsid}' is owned by the plugin '${lexicon.plugin.id}'. Remove it from the plugin's page.`, { status: 409 });
        if (source === "network" && options.deleteRecords && lexicon.type !== "record") {
          throw new AdminApiError("invalid", "Only a record lexicon has records to delete.", { status: 400 });
        }
        lexicons.splice(index, 1);
        if (source === "network" && options.deleteRecords) {
          const now = new Date().toISOString();
          const id = `del-${Date.now()}`;
          jobs.unshift({ id, type: "happyview.delete-collection", status: "running", input: { collection: nsid }, progress: null, result: null, error: null, createdBy: HAPPYPROTO.did, attempt: 1, createdAt: now, startedAt: now, completedAt: null });
          return { jobId: id };
        }
        return {};
      }),

    updateLexiconSettings: (nsid, patch: LexiconSettingsPatch) =>
      write(() => {
        const lexicon = find(nsid);
        if (lexicon.source === "project" && lexicon.locked !== false && (patch.indexed !== undefined || patch.tokenCost !== undefined || patch.rateLimited !== undefined)) {
          throw new AdminApiError("invalid", `Defined in ${lexicon.path ?? "the project file"}. Change it there.`, { status: 409 });
        }
        if (lexicon.source === "project" && (patch.indexed !== undefined || patch.tokenCost !== undefined || patch.rateLimited !== undefined)) {
          lexicon.editedSinceDeploy = { at: new Date().toISOString(), by: HAPPYPROTO.did };
        }
        if (lexicon.source === "network" && (patch.tokenCost !== undefined || patch.rateLimited !== undefined)) {
          throw new AdminApiError("invalid", "A network lexicon's token cost and rate limiting aren't changed here.", { status: 409 });
        }
        if (patch.tokenCost !== undefined && patch.tokenCost !== null && (!Number.isInteger(patch.tokenCost) || patch.tokenCost < 0)) {
          throw new AdminApiError("invalid", "Token cost must be a whole number, 0 or more.", { status: 400 });
        }
        lexicon.settings = { ...lexicon.settings, ...patch };
        if (patch.autoPublish !== undefined && patch.autoPublish !== null && lexicon.publication) {
          // Rule-wide: every lexicon under the same rule follows.
          const pattern = lexicon.publication.rulePattern;
          const autoPublish = patch.autoPublish;
          for (const other of lexicons) {
            if (other.publication && other.publication.rulePattern === pattern) {
              other.publication = { ...other.publication, autoPublish };
              other.settings = { ...other.settings, autoPublish };
            }
          }
        }
      }),

    resolveNetworkLexicon: async (nsid, signal) => {
      const found = await read(() => {
        if (!isNsid(nsid)) throw new AdminApiError("invalid", `${nsid} isn't a valid NSID.`, { status: 400 });
        const published = NETWORK_LEXICONS[nsid];
        if (!published) throw new AdminApiError("not-found", `No lexicon found for ${nsid}. Its authority may not publish one.`, { status: 404 });
        const type = (published.json as { defs: { main?: { type?: string } } }).defs.main?.type as LexiconType | undefined;
        return { nsid, authorityDid: published.authorityDid, type, json: structuredClone(published.json), exists: lexicons.some((l) => l.nsid === nsid) };
      });
      if (signal?.aborted) throw new DOMException("The lookup was replaced.", "AbortError");
      return found;
    },

    addNetworkLexicon: (nsid, { indexed, backfill }) =>
      write(() => {
        const published = NETWORK_LEXICONS[nsid];
        if (!published) throw new AdminApiError("not-found", `No lexicon found for ${nsid}.`, { status: 404 });
        const type = ((published.json as { defs: { main?: { type?: string } } }).defs.main?.type as LexiconType | undefined) ?? "definitions";
        const now = new Date().toISOString();
        const existing = lexicons.findIndex((l) => l.nsid === nsid);
        if (existing !== -1) lexicons.splice(existing, 1);
        const index = type === "record" && indexed !== false;
        lexicons.push({
          nsid,
          type,
          source: "network",
          json: structuredClone(published.json),
          recordCount: type === "record" ? 0 : undefined,
          createdAt: now,
          updatedAt: now,
          settings: type === "record" ? { indexed: index, defaultTokenCost: 3, autoPublish: null } : { defaultTokenCost: 3, autoPublish: null },
          authorityDid: published.authorityDid,
          authorityHandle: published.authorityHandle,
          backfill: index && backfill !== false,
          lastFetchedAt: now,
        });
        let backfillJobId: string | null = null;
        if (index && backfill !== false) {
          backfillJobId = `backfill-${Date.now()}`;
          jobs.unshift({ id: backfillJobId, type: "happyview.backfill", status: "running", input: { collection: nsid, scope: "network", source: "store-pass" }, progress: null, result: null, error: null, createdBy: HAPPYPROTO.did, attempt: 1, createdAt: now, startedAt: now, completedAt: null });
        }
        return { nsid, authorityDid: published.authorityDid, revision: 1, backfillJobId };
      }),

    refetchNetworkLexicon: (nsid) =>
      write(() => {
        const lexicon = find(nsid);
        if (lexicon.source !== "network") throw new AdminApiError("invalid", `'${nsid}' isn't a network lexicon.`, { status: 400 });
        lexicon.lastFetchedAt = new Date().toISOString();
      }),

    listLexiconServices: (nsid) => read(() => [...(services.get(find(nsid).nsid) ?? [])]),

    removeLexiconFromService: (nsid, serviceId) =>
      write(() => {
        const list = services.get(nsid) ?? [];
        services.set(nsid, list.filter((s) => s.id !== serviceId));
      }),

    listRecords: (nsid, query = {}) => read(() => recordsOf(find(nsid), query)),

    getRecord: (uri) =>
      read(() => {
        const parts = parseAtUri(uri);
        const lexicon = parts && visible().find((l) => l.nsid === parts.collection);
        if (lexicon && !deletedRecords.has(uri)) {
          for (let i = 0; i < Math.min(lexicon.recordCount ?? 0, SEARCH_WINDOW); i++) {
            const record = recordAt(lexicon, i);
            if (record.uri === uri) return record;
          }
        }
        throw new AdminApiError("not-found", "This record isn't indexed here.", { status: 404 });
      }),

    deleteRecord: (uri) =>
      write(() => {
        deletedRecords.add(uri);
      }),

    recordDeletion: (nsid) =>
      read(() => {
        const lexicon = find(nsid);
        if (lexicon.type !== "record") throw new AdminApiError("invalid", `'${nsid}' is a ${lexicon.type} lexicon, so it stores no records of its own`, { status: 400 });
        return { count: liveCount(lexicon) ?? 0, deletable: true, reason: null };
      }),

    deleteCollectionRecords: (nsid) =>
      write(() => {
        find(nsid);
        const now = new Date().toISOString();
        const id = `del-${Date.now()}`;
        jobs.unshift({ id, type: "happyview.delete-collection", status: "pending", input: { collection: nsid }, progress: null, result: null, error: null, createdBy: HAPPYPROTO.did, attempt: 1, createdAt: now, startedAt: null, completedAt: null });
        return { jobId: id };
      }),

    reconcileCollection: (nsid, { apply }) =>
      write(() => {
        const lexicon = find(nsid);
        if (lexicon.type !== "record") throw new AdminApiError("invalid", `'${nsid}' is not a record collection this instance has a lexicon for`, { status: 400 });
        if (lexicon.settings.indexed === false) {
          throw new AdminApiError("invalid", `'${nsid}' is not an indexed record collection here, so nothing would apply its deletes. Index it first.`, { status: 400 });
        }
        const now = new Date().toISOString();
        const id = `rec-${Date.now()}`;
        jobs.unshift({ id, type: "happyview.reconcile-collection", status: "pending", input: { collection: nsid, dry_run: !apply }, progress: null, result: null, error: null, createdBy: HAPPYPROTO.did, attempt: 1, createdAt: now, startedAt: null, completedAt: null });
        return { jobId: id };
      }),

    listScripts: () => read(() => visibleScripts().map(summarizeScript)),

    listDerelictHooks: () =>
      read(() => (mode === "empty" ? [] : [{ triggerId: "hook:pluginx/search.beforeIndex", pluginId: "pluginx", hook: "search.beforeIndex", reason: "plugin_not_installed" }])),

    migrateScript: (id, { source, apply, allowMarkers } = {}) => {
      const script = scripts.find((s) => s.id === id);
      if (source === undefined && !script) return Promise.reject(new AdminApiError("not-found", `script '${id}' not found`, { status: 404 }));
      const result = fixtureCodemod(source ?? script!.body);
      if (!apply) return read(() => ({ source: result.source, notes: result.notes, changed: result.changed }));
      return write(() => {
        if (result.changed && result.notes.length > 0 && !allowMarkers) throw new AdminApiError("invalid", "The rewrite still has codemod markers. Apply with them, or finish them by hand.", { status: 409 });
        if (result.changed) Object.assign(script!, { body: result.source, needsMigration: result.remaining, updatedAt: new Date().toISOString() });
        return { source: result.source, notes: result.notes, changed: result.changed };
      });
    },

    // As HappyView: backfills are listed apart from the other jobs.
    backfillFailures: (id) =>
      read(() => {
        const job = jobs.find((j) => j.id === id);
        if (!job) throw new AdminApiError("not-found", "No backfill with that id.", { status: 404 });
        return { counts: failures.get(id) ?? [], capped: false, cap: 50_000 };
      }),
    backfillErrors: (id, query) =>
      read(() => {
        const kind = (failures.get(id) ?? []).find((c) => c.kind === query.kind);
        const all = Array.from({ length: Math.min(kind?.count ?? 0, 60) }, (_, i) => ({
          did: fixtureDid(i + query.kind.length * 1000),
          collection: (jobs.find((j) => j.id === id)?.backfill?.collection ?? null) as string | null,
          message: FAILURE_MESSAGES[query.kind] ?? "it failed",
          attempts: query.kind === "timeout" ? 3 : 1,
          lastAt: new Date(NOW - (i + 1) * MINUTE).toISOString(),
        }));
        const start = query.cursor ? Number(query.cursor) : 0;
        const limit = query.limit ?? 25;
        return { errors: all.slice(start, start + limit), cursor: start + limit < all.length ? String(start + limit) : null };
      }),
    retryBackfillFailures: (id, kinds) =>
      write(() => {
        const job = jobs.find((j) => j.id === id);
        if (!job) throw new AdminApiError("not-found", "No backfill with that id.", { status: 404 });
        const taken = (failures.get(id) ?? []).filter((c) => c.retryable && (!kinds || kinds.includes(c.kind)));
        if (taken.length === 0) throw new AdminApiError("invalid", "no retryable failures for this job", { status: 400 });
        const now = new Date().toISOString();
        const next = `bf-retry-${Date.now()}`;
        const repos = taken.reduce((n, c) => n + c.count, 0);
        jobs.unshift({
          id: next,
          type: "happyview.backfill",
          status: "running",
          input: { collection: job.backfill?.collection, scope: "dids", source: "crawl" },
          progress: { processed: 0, total: repos, unit: "repos" },
          result: null,
          error: null,
          createdBy: "",
          attempt: 1,
          createdAt: now,
          startedAt: now,
          completedAt: null,
          backfill: backfillInfo({ collection: job.backfill?.collection ?? null, scope: "dids", stage: "resolving_pds", totalRepos: repos, processedRepos: 0 }),
        });
        return { id: next };
      }),
    backfillRepos: (id, query) =>
      read(() => {
        const info = jobs.find((j) => j.id === id)?.backfill;
        const done = info?.processedRepos ?? 0;
        const found = info?.totalRepos ?? 0;
        const size = clearedDetails.has(id) ? 0 : Math.min(query.phase === "fetched" ? done : Math.max(0, found - done), info?.recentCompletionsLimit ?? 70, 70);
        const all = Array.from({ length: size }, (_, i) => ({
          did: fixtureDid(i + (query.phase === "fetched" ? 5000 : 9000)),
          pdsEndpoint: query.phase === "fetched" ? PDS_HOSTS[i % PDS_HOSTS.length]! : null,
          recordsFetched: query.phase === "fetched" ? (i * 37) % 400 : 0,
        }));
        const start = query.cursor ? Number(query.cursor) : 0;
        const limit = query.limit ?? 25;
        return { repos: all.slice(start, start + limit), cursor: start + limit < all.length ? String(start + limit) : null };
      }),
    backfillPdsSummary: (id) =>
      read(() => {
        const info = jobs.find((j) => j.id === id)?.backfill;
        if (!info?.resolvedRepos || clearedDetails.has(id)) return [];
        const shares = [0.71, 0.24, 0.05];
        return PDS_HOSTS.map((host, i) => ({
          pdsEndpoint: host,
          totalRepos: Math.round(info.resolvedRepos! * shares[i]!),
          completedRepos: Math.round((info.processedRepos ?? 0) * shares[i]!),
          totalRecords: Math.round((info.totalRecords ?? 0) * shares[i]!),
          rateLimited: i === 2 ? info.rateLimited : 0,
        }));
      }),
    clearBackfillDetails: (id) =>
      write(() => {
        const job = jobs.find((j) => j.id === id);
        if (!job?.backfill) throw new AdminApiError("not-found", "backfill job not found", { status: 404 });
        if (["running", "pausing", "paused", "cancelling"].includes(job.status)) {
          throw new AdminApiError("invalid", `job is ${job.status}; only completed, cancelled or failed jobs can be flushed`, { status: 409 });
        }
        clearedDetails.add(id);
      }),
    clearAllBackfillDetails: () =>
      write(() => {
        for (const job of jobs) if (job.backfill && ["completed", "cancelled", "failed"].includes(job.status)) clearedDetails.add(job.id);
      }),

    listJobSchedules: () => read(() => (mode === "empty" ? [] : schedules.map((s) => ({ ...s })))),
    getJobSchedule: (id) =>
      read(() => {
        const found = schedules.find((s) => s.id === id);
        if (!found) throw new AdminApiError("not-found", "job schedule not found", { status: 404 });
        return { ...found };
      }),
    pauseJobSchedule: (id) =>
      write(() => {
        const found = schedules.find((s) => s.id === id);
        if (!found) throw new AdminApiError("not-found", "job schedule not found", { status: 404 });
        found.enabled = false;
        return { ...found };
      }),
    resumeJobSchedule: (id) =>
      write(() => {
        const found = schedules.find((s) => s.id === id);
        if (!found) throw new AdminApiError("not-found", "job schedule not found", { status: 404 });
        found.enabled = true;
        return { ...found };
      }),
    deleteJobSchedule: (id) =>
      write(() => {
        const at = schedules.findIndex((s) => s.id === id);
        if (at < 0) throw new AdminApiError("not-found", "job schedule not found", { status: 404 });
        if (schedules[at]!.source !== "admin") throw new AdminApiError("invalid", `job schedule ${id} is declared in happyview.toml; change it there, or pause it`, { status: 409 });
        schedules.splice(at, 1);
      }),

    getRunningVersion: () => read(() => "3.0.0-beta.40"),

    // The fixture's store backfills the game collection and the standard documents whole; the rest are crawled.
    backfillCollection: (nsid) => read((): BackfillCollection => collectionSummary(nsid)),
    backfillExecutor: (nsid) => read(() => collectionSummary(nsid).executor),

    listBackfills: () => read(() => (mode === "empty" ? [] : jobs.filter((j) => j.type === "happyview.backfill").map((j) => ({ ...j })))),

    listJobs: (query = {}) =>
      read((): JobPage => {
        // As the instance does it (happyview#613): backfills merged in when asked, filtered and ordered with the jobs.
        let list = mode === "empty" ? [] : jobs.filter((j) => (query.includeBackfills || j.type !== "happyview.backfill") && jobMatches(j, query));
        if (query.dir === "asc") list = [...list].reverse();
        const page = pageOf(list, query.cursor, query.limit ?? 25);
        return { jobs: page.items.map((j) => ({ ...j })), cursor: page.cursor, backfillsMerged: query.includeBackfills };
      }),

    getJob: (id) =>
      read(() => {
        const job = (mode === "empty" ? [] : jobs).find((j) => j.id === id);
        if (!job) throw new AdminApiError("not-found", "No job with that id.", { status: 404 });
        return { ...job };
      }),

    getJobLogs: (id, query = {}) =>
      read(() => {
        const all = mode === "empty" ? [] : (jobLogs.get(id) ?? []);
        const start = query.after ? all.findIndex((l) => l.id === query.after) + 1 : 0;
        const limit = query.limit ?? 500;
        const logs = all.slice(start, start + limit);
        return { logs, cursor: start + limit < all.length ? logs[logs.length - 1]!.id : null };
      }),

    cancelJob: (id) =>
      write(() => {
        const job = jobs.find((j) => j.id === id);
        if (!job) throw new AdminApiError("not-found", "No job with that id.", { status: 404 });
        if (["completed", "failed", "cancelled"].includes(job.status)) {
          throw new AdminApiError("invalid", "This job has already finished.", { status: 409 });
        }
        job.status = job.status === "running" ? "cancelling" : "cancelled";
      }),

    pauseJob: (id) =>
      write(() => {
        const job = jobs.find((j) => j.id === id);
        if (!job || job.status !== "running") throw new AdminApiError("invalid", "Only a running job can be paused.", { status: 409 });
        job.status = "pausing";
      }),

    resumeJob: (id) =>
      write(() => {
        const job = jobs.find((j) => j.id === id);
        const replay = job?.status === "failed" && job.backfill?.source === "replay";
        if (!job || (job.status !== "paused" && !replay)) throw new AdminApiError("invalid", "Only a paused job can be resumed.", { status: 409 });
        job.status = job.backfill ? "running" : "pending";
        if (job.backfill) {
          job.error = null;
          job.completedAt = null;
        }
      }),

    listEvents: (query = {}) =>
      read((): EventPage => {
        const list = (mode === "empty" ? [] : events)
          .filter((e) => !query.severity || query.severity.split(",").includes(e.severity))
          .filter((e) => !query.category || query.category.split(",").some((c) => e.type.startsWith(`${c}.`)))
          // Case-sensitive, as Postgres's LIKE is: the stricter of HappyView's backends.
          .filter((e) => !query.subject || subjectLike(e.subject, query.subject))
          .filter((e) => !query.after || e.createdAt >= query.after)
          .filter((e) => !query.before || e.createdAt < query.before);
        const page = pageOf(list, query.cursor, query.limit ?? 50);
        return { events: page.items, cursor: page.cursor };
      }),

    listGrantReads: (grantId) =>
      read((): EventPage => ({
        events:
          grantId === "grant-fixture-1"
            ? [
                { id: "read-1", type: "space.get", severity: "info", actorDid: HAPPYPROTO.did, subject: grantId, detail: { action: "records", uris: [`at://did:plc:fxdanaaaaaaaaaaaaaaaaaaa/${NS}.reaction/3l2a`, `at://did:plc:fxdanaaaaaaaaaaaaaaaaaaa/${NS}.post/3l2b`] }, createdAt: new Date(NOW - 20 * MINUTE).toISOString() },
                { id: "read-2", type: "space.get", severity: "info", actorDid: HAPPYPROTO.did, subject: grantId, detail: { action: "blob", cid: "bafkreifixtureblob" }, createdAt: new Date(NOW - 18 * MINUTE).toISOString() },
              ]
            : [],
      })),

    countEvents: (filter) => read(() => (mode === "empty" ? [] : events).filter((e) => purged(e, filter)).length),

    purgeEvents: (filter) =>
      write(() => {
        const id = `purge-${Date.now()}`;
        for (let i = events.length - 1; i >= 0; i--) {
          if (purged(events[i]!, filter)) events.splice(i, 1);
        }
        const now = new Date().toISOString();
        jobs.unshift({ id, type: "happyview.purge-event-logs", status: "completed", input: { ...filter, protected: "exclude" }, progress: null, result: null, error: null, createdBy: HAPPYPROTO.did, attempt: 1, createdAt: now, startedAt: now, completedAt: now });
        return { jobId: id };
      }),

    getPermissionCatalog: () =>
      read(() => ({
        permissions: permissionCatalog(),
        templates: [
          { key: "viewer", label: "Viewer", permissions: ["lexicons:read", "records:read", "stats:read", "events:read"] },
          { key: "maintainer", label: "Maintainer", permissions: ["lexicons:read", "lexicons:create", "records:read", "scripts:read", "scripts:manage", "backfill:read", "backfill:create", "jobs:read", "stats:read", "events:read"] },
          { key: "full_access", label: "Full access", permissions: permissionCatalog().map((p) => p.key) },
        ],
      })),

    addTeamMember: (did, template) =>
      write(() => {
        if (!did.startsWith("did:")) throw new AdminApiError("invalid", "That isn't a DID.", { status: 400 });
        if (team.some((m) => m.did === did)) throw new AdminApiError("invalid", "That account is already on the team.", { status: 409 });
        // HappyView grants Viewer when no template is given (HAP-549).
        const presets: Record<string, string[]> = { viewer: ["lexicons:read", "records:read", "stats:read", "events:read"], full_access: permissionCatalog().map((p) => p.key) };
        team.push({ id: `u${Date.now()}`, did, handle: undefined, isSuper: false, permissions: presets[template ?? "viewer"] ?? presets.viewer!, createdAt: new Date().toISOString(), lastUsedAt: null });
      }),

    updateTeamPermissions: (id, change) =>
      write(() => {
        const member = team.find((m) => m.id === id);
        if (!member) throw new AdminApiError("not-found", "No such member.", { status: 404 });
        if (member.isSuper) throw new AdminApiError("forbidden", "Cannot modify super user's permissions", { status: 403 });
        member.permissions = [...new Set([...member.permissions.filter((p) => !change.revoke.includes(p)), ...change.grant])];
      }),

    removeTeamMember: (id) =>
      write(() => {
        const index = team.findIndex((m) => m.id === id);
        if (index === -1) throw new AdminApiError("not-found", "No such member.", { status: 404 });
        if (team[index]!.isSuper) throw new AdminApiError("forbidden", "The owner can't be removed.", { status: 403 });
        team.splice(index, 1);
      }),

    transferOwnership: (id) =>
      write(() => {
        const next = team.find((m) => m.id === id);
        if (!next) throw new AdminApiError("not-found", `user '${id}' not found`, { status: 404 });
        for (const member of team) member.isSuper = member === next;
        next.permissions = ["*"];
      }),

    listPermissions: () => read(() => permissionCatalog()),

    listApiKeys: () => read(() => (mode === "empty" ? [] : apiKeys.map((k) => ({ ...k })))),

    pageApiKeys: (query) =>
      read(() =>
        pageList(
          mode === "empty" ? [] : apiKeys.map((k) => ({ ...k })),
          query,
          (k) => [k.name, k.prefix],
          { revoked: (k, v) => String(k.revokedAt !== null) === v, permission: (k, v) => k.permissions.includes(v) },
          { name: (k) => k.name.toLowerCase(), created_at: (k) => k.createdAt, last_used_at: (k) => k.lastUsedAt ?? undefined },
          "name",
        ),
      ),

    getXrpcProxy: () => read(() => (mode === "empty" ? { mode: "open", nsids: [], routing: "authority" } : { ...proxy, nsids: [...proxy.nsids] })),

    setXrpcProxy: (next) =>
      write(() => {
        if (!["disabled", "open", "allowlist", "blocklist"].includes(next.mode)) throw new AdminApiError("invalid", "Unknown mode.", { status: 422 });
        const listed = next.mode === "allowlist" || next.mode === "blocklist";
        for (const pattern of listed ? next.nsids : []) {
          if (!/^[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)+(\.\*)?$/.test(pattern) && !/^[a-zA-Z0-9-]+\.\*$/.test(pattern)) {
            throw new AdminApiError("invalid", `${pattern} isn't a valid pattern.`, { status: 400 });
          }
        }
        proxy = { mode: next.mode, nsids: listed ? [...next.nsids] : [], routing: next.routing };
      }),

    listScriptVariables: () =>
      read(() => (mode === "empty" ? [] : [...variables].map(([key, { updatedAt, unreadable }]) => ({ key, updatedAt, unreadable })))),

    setScriptVariable: (key, value) =>
      write(() => {
        if (!/^[A-Z][A-Z0-9_]*$/.test(key)) throw new AdminApiError("invalid", "Use capital letters, digits and underscores, starting with a letter.", { status: 400 });
        if (!value) throw new AdminApiError("invalid", "A variable needs a value.", { status: 400 });
        variables.set(key, { updatedAt: new Date().toISOString(), unreadable: false });
      }),

    deleteScriptVariable: (key) =>
      write(() => {
        if (!variables.delete(key)) throw new AdminApiError("not-found", "No variable with that key.", { status: 404 });
      }),

    createApiKey: (name, permissions) =>
      write(() => {
        if (!name.trim()) throw new AdminApiError("invalid", "A key needs a name.", { status: 400 });
        if (permissions.length === 0) throw new AdminApiError("invalid", "Give the key at least one permission.", { status: 400 });
        const secret = `hv_${Array.from({ length: 32 }, () => "0123456789abcdef"[Math.floor(Math.random() * 16)]).join("")}`;
        const key = { id: `k${apiKeys.length + 1}`, name: name.trim(), prefix: secret.slice(0, 11), permissions, createdAt: new Date().toISOString(), lastUsedAt: null, revokedAt: null };
        apiKeys.unshift(key);
        return { key: { ...key }, secret };
      }),

    revokeApiKey: (id) =>
      write(() => {
        const key = apiKeys.find((k) => k.id === id);
        if (!key) throw new AdminApiError("not-found", "No key with that id.", { status: 404 });
        key.revokedAt = new Date().toISOString();
      }),

    addLabeler: (did) =>
      write(() => {
        if (!/^did:[a-z]+:[A-Za-z0-9._:%-]+$/.test(did)) throw new AdminApiError("invalid", "That isn't a DID.", { status: 400 });
        if (labelers.has(did)) throw new AdminApiError("invalid", "This instance already subscribes to that labeler.", { status: 409 });
        const now = new Date().toISOString();
        labelers.set(did, { status: "active", createdAt: now, updatedAt: now });
      }),

    setLabelerPaused: (did, paused) =>
      write(() => {
        const labeler = labelers.get(did);
        if (!labeler) throw new AdminApiError("not-found", "No labeler with that DID.", { status: 404 });
        labeler.status = paused ? "paused" : "active";
        labeler.updatedAt = new Date().toISOString();
      }),

    removeLabeler: (did) =>
      write(() => {
        if (labelers.get(did)?.declared) throw new AdminApiError("invalid", "Declared in happyview.toml. Remove it from the file to unsubscribe.", { status: 409 });
        if (!labelers.delete(did)) throw new AdminApiError("not-found", "No labeler with that DID.", { status: 404 });
      }),

    listScriptLanguages: () => read(() => ["javascript", "lua", "typescript"]),

    // The files a real interpreter rendered (Lua) or the shape it renders (.d.ts), loaded only when asked.
    getEditorDeclarations: async (language) => {
      const files = await import("./declarations/fixture").then((m) => m.fixtureDeclarations(language));
      return read(() => {
        if (!files) throw new AdminApiError("not-found", `No interpreter for the language '${language}'.`, { status: 404 });
        return files;
      });
    },

    saveScript: (input) =>
      write(() => {
        refuseRemovedGlobals(input.language, input.body);
        putScript(input);
      }),

    updateScript: (id, patch) =>
      write(() => {
        const existing = scripts.find((sc) => sc.id === id);
        if (!existing) throw new AdminApiError("not-found", "No script with that id.", { status: 404 });
        if (patch.language === undefined && patch.body === undefined && patch.description === undefined) {
          throw new AdminApiError("invalid", "patch requires at least one of: script_type, body, description", { status: 400 });
        }
        if (patch.language !== undefined && patch.body === undefined) {
          throw new AdminApiError("invalid", "patching script_type requires body alongside (so the server can re-validate)", { status: 400 });
        }
        const description = patch.description === undefined ? existing.description : (patch.description ?? undefined);
        if (patch.body !== undefined) refuseRemovedGlobals(patch.language ?? existing.language, patch.body);
        putScript({ id, language: patch.language ?? existing.language, body: patch.body ?? existing.body, description });
      }),

    deleteScript: (id) =>
      write(() => {
        const index = scripts.findIndex((sc) => sc.id === id);
        if (index === -1) throw new AdminApiError("not-found", "No script with that id.", { status: 404 });
        if (scripts[index]!.source === "project" && scripts[index]!.locked !== false) throw new AdminApiError("invalid", "A project file defines this script.", { status: 409 });
        scripts.splice(index, 1);
      }),

    startBackfill: (input) =>
      write(() => {
        // As HappyView refuses them (POST /admin/backfill).
        if (input.source === "replay" && input.dids?.length) {
          throw new AdminApiError("invalid", "replay is only available for collection backfills; account backfills always crawl", { status: 400 });
        }
        if (input.relayCursor && !input.collection) throw new AdminApiError("invalid", "relay_cursor needs the collection it is a cursor of", { status: 400 });
        const now = new Date().toISOString();
        const id = `bf-${Math.random().toString(16).slice(2, 10)}-4000-8000-${Date.now()}`;
        const source = input.source ?? "auto";
        jobs.unshift({
          id,
          type: "happyview.backfill",
          status: "running",
          input: { collection: input.collection ?? "all", dids: input.dids ?? "all", source },
          progress: { processed: 0, total: input.collection ? (lexicons.find((l) => l.nsid === input.collection)?.recordCount ?? 0) : 0, rate_per_s: 0 },
          result: null,
          error: null,
          createdBy: HAPPYPROTO.did,
          attempt: 1,
          createdAt: now,
          startedAt: now,
          completedAt: null,
          backfill: backfillInfo({
            collection: input.collection ?? null,
            scope: input.dids?.length ? "dids" : "network",
            did: input.dids?.length === 1 ? input.dids[0]! : null,
            source,
            stage: input.relayCursor ? "discovering_repos" : "pending",
            discoveryComplete: false,
          }),
        });
        return { jobId: id };
      }),

    createApiClient: (input) =>
      write(() => {
        if (!input.name.trim()) throw new AdminApiError("invalid", "A client needs a name.", { status: 400 });
        for (const url of [input.clientIdUrl, input.clientUri]) {
          if (!/^https?:\/\//.test(url)) throw new AdminApiError("invalid", `${url || "A URL"} isn't a web URL.`, { status: 400 });
        }
        const hex = (n: number) => Array.from({ length: n }, () => "0123456789abcdef"[Math.floor(Math.random() * 16)]).join("");
        const client = {
          id: `01J${hex(8).toUpperCase()}`,
          key: `hvc_${hex(12)}`,
          name: input.name.trim(),
          clientUri: input.clientUri,
          clientIdUrl: input.clientIdUrl,
          scopes: input.scopes || "atproto",
          rateLimitCapacity: input.rateLimit?.mode === "custom" ? input.rateLimit.capacity : null,
          rateLimitRefill: input.rateLimit?.mode === "custom" ? input.rateLimit.refill : null,
          rateLimitEnabled: input.rateLimit?.mode !== "off",
          redirectUris: input.redirectUris,
          type: input.type,
          active: true,
          createdAt: new Date().toISOString(),
          builtin: false,
          spaceConsent: input.requireSpaceConsent ?? false,
          allowedOrigins: input.type === "public" ? (input.allowedOrigins ?? []) : undefined,
          ownerDid: null,
          parentClientId: null,
        };
        apiClients.unshift(client);
        return { client: { ...client }, secret: input.type === "confidential" ? `hvs_${hex(32)}` : null };
      }),

    deleteApiClient: (id) =>
      write(() => {
        const index = apiClients.findIndex((c) => c.id === id);
        if (index === -1) throw new AdminApiError("not-found", "No client with that id.", { status: 404 });
        if (apiClients[index]!.builtin) throw new AdminApiError("invalid", "HappyView's built-in client can't be removed.", { status: 409 });
        apiClients.splice(index, 1);
      }),

    setApiClientSpaceConsent: (id, required) =>
      write(() => {
        const client = apiClients.find((c) => c.id === id);
        if (!client) throw new AdminApiError("not-found", "No client with that id.", { status: 404 });
        if (client.builtin) throw new AdminApiError("invalid", "HappyView's built-in client can't be changed.", { status: 409 });
        client.spaceConsent = required;
      }),

    getInstanceInfo: () =>
      read(() => ({
        version: "3.0.0-beta.40",
        publicUrl: "https://cartridge.happyview.dev",
        database: "postgres",
        jetstreamUrl: "wss://jetstream2.us-east.bsky.network/subscribe",
        relayUrl: "https://bsky.network",
        plcUrl: "https://plc.directory",
        configErrors: [],
      })),
    getUpdateStatus: () =>
      read(() => ({
        state: "available" as const,
        current: "3.0.0-beta.40",
        channel: "beta",
        available: {
          version: "3.0.0-beta.41",
          channel: "beta",
          releaseUrl: "https://github.com/gamesgamesgamesgamesgames/happyview/releases/tag/v3.0.0-beta.41",
          upgradeGuideUrl: "https://happyview.dev/docs/upgrading",
          severity: "routine" as const,
        },
        otherLine: null,
        checkedAt: new Date(NOW - 2 * 3600_000).toISOString(),
        lastError: null,
        managed: false,
      })),
    getIngestStatus: () => read(() => ({ paused: options.fresh === true, invalid: false })),
    telemetry: {
      get: () => read(() => ({ ...telemetry })),
      update: (change) =>
        write(() => {
          if (change.contact !== undefined && change.contact.length > 512) throw new AdminApiError("invalid", "contact must be at most 512 characters", { status: 400 });
          for (const [key, value] of Object.entries(change)) if (value !== undefined) Object.assign(telemetry, { [key]: value });
          if (change.contact !== undefined) telemetry.contact = change.contact.trim() || null;
          telemetry.prompted = true;
          return { ...telemetry };
        }),
      dismiss: () =>
        write(() => {
          telemetry.prompted = true;
          return { ...telemetry };
        }),
      preview: () =>
        read(() => ({
          instance_id: telemetry.mode === "off" ? null : "6f1c0e4a-2b9d-4c51-9a7e-0d3f5b8e1c27",
          version: "3.0.0-beta.40",
          database: "postgres",
          counters: { records_indexed: 1840211, xrpc_requests: 98213, scripts_run: 4112 },
          lexicons: {
            count: lexicons.length,
            ...(telemetry.lexiconNames ? { names: lexicons.map((l) => l.nsid) } : {}),
            ...(telemetry.lexiconStructure ? { structure: { records: 6, queries: 3, procedures: 2, max_depth: 4 } } : {}),
          },
          ...(telemetry.contact ? { contact: telemetry.contact } : {}),
        })),
      send: () => write(() => ({ cohortSize: telemetry.mode === "off" ? null : 14 })),
    },
    getRateLimitDefaults: () => Promise.resolve({ capacity: 100, refill: 2 }),
    getFeatures: () =>
      Promise.resolve({
        spaces: settings.get("feature.spaces_enabled")?.value !== "false",
        spaceInspector: settings.get("feature.space_inspector_enabled")?.value !== "false",
      }),

    updateApiClient: (id, patch) =>
      write(() => {
        const client = apiClients.find((c) => c.id === id);
        if (!client) throw new AdminApiError("not-found", "No client with that id.", { status: 404 });
        if (client.builtin) throw new AdminApiError("invalid", "HappyView's built-in client can't be changed.", { status: 409 });
        if (patch.name !== undefined) {
          if (!patch.name.trim()) throw new AdminApiError("invalid", "A client needs a name.", { status: 400 });
          client.name = patch.name.trim();
        }
        if (patch.clientUri !== undefined) client.clientUri = patch.clientUri;
        if (patch.redirectUris !== undefined) client.redirectUris = patch.redirectUris;
        if (patch.scopes !== undefined) client.scopes = patch.scopes || "atproto";
        if (patch.allowedOrigins !== undefined) client.allowedOrigins = [...patch.allowedOrigins];
        if (patch.rateLimit) {
          client.rateLimitEnabled = patch.rateLimit.mode !== "off";
          // Off keeps the values, as HappyView does, for a switch back to custom.
          if (patch.rateLimit.mode !== "off") {
            client.rateLimitCapacity = patch.rateLimit.mode === "custom" ? patch.rateLimit.capacity : null;
            client.rateLimitRefill = patch.rateLimit.mode === "custom" ? patch.rateLimit.refill : null;
          }
        }
      }),

    setApiClientActive: (id, active) =>
      write(() => {
        const client = apiClients.find((c) => c.id === id);
        if (!client) throw new AdminApiError("not-found", "No client with that id.", { status: 404 });
        if (client.builtin) throw new AdminApiError("invalid", "HappyView's built-in client can't be changed.", { status: 409 });
        client.active = active;
      }),

    listSpaces: (query = {}) =>
      read(() => {
        if (!inspector().enabled) return { spaces: [], unavailable: "The space inspector is turned off on this instance." };
        const page = pageOf(mode === "empty" ? [] : spaces, query.cursor, query.limit ?? 25);
        return { spaces: page.items.map((sp) => structuredClone(sp)), cursor: page.cursor };
      }),

    getSpace: (id) =>
      read(() => {
        inspectorOn();
        const space = spaceById(id);
        const counts = new Map<string, number>();
        for (const r of spaceRecords.get(id)!) counts.set(r.collection, (counts.get(r.collection) ?? 0) + 1);
        return { space: structuredClone(space), members: membersOf(space), collections: [...counts].map(([collection, count]) => ({ collection, count })) };
      }),

    listRetiredSpaces: () =>
      read(() => {
        const retired = mode === "empty" ? [] : spaces.filter(retiredShape);
        return {
          count: retired.length,
          spaces: inspector().enabled
            ? retired.map((sp) => ({ id: sp.id, uri: sp.uri, type: sp.type, key: sp.key, creatorDid: sp.creatorDid, readPolicy: sp.readPolicy, writePolicy: sp.writePolicy, allowedApps: sp.appAccess.kind === "allow-list" ? [...sp.appAccess.allowed] : null }))
            : null,
        };
      }),

    convertSpace: (id, to, managingApp) =>
      write(() => {
        inspectorOn();
        const space = spaceById(id);
        if (!retiredShape(space)) throw new AdminApiError("invalid", "This space already has a policy; change it with com.atproto.space.updateSpace", { status: 409 });
        if (to === "memberspace") {
          space.readPolicy = space.writePolicy = { kind: "members" };
          return { droppedAllowedApps: null };
        }
        const apps = [...new Set([space.readPolicy, space.writePolicy].flatMap((rule) => (rule.kind === "app" ? [rule.app] : [])))];
        const app = apps.length > 1 ? managingApp : apps[0];
        if (!app || !apps.includes(app)) throw new AdminApiError("invalid", "Name the managing app the managedspace keeps.", { status: 400 });
        const dropped = space.appAccess.kind === "allow-list" ? space.appAccess.allowed : null;
        space.readPolicy = space.writePolicy = { kind: "app", app };
        space.appAccess = { kind: "open" };
        membersCleared.add(space.id);
        return { droppedAllowedApps: dropped };
      }),

    getInspector: () => read(() => inspector()),

    getSpaceAccess: (id) =>
      read(() => {
        inspectorOn();
        const space = spaceById(id);
        const live = liveGrants();
        const own = live.find((g) => g.scope === "space" && g.target === id);
        if (own) return bareGrant(own);
        const present = spaceAccounts(space);
        const account = live.filter((g) => g.scope === "account" && present.has(g.target)).sort((a, b) => b.expiresAt.localeCompare(a.expiresAt))[0];
        return account ? bareGrant(account) : null;
      }),

    getAccountAccess: (did) =>
      read(() => {
        inspectorOn();
        const found = liveGrants().find((g) => g.scope === "account" && g.target === did);
        return found ? bareGrant(found) : null;
      }),

    requestAccess: ({ scope, target, reason, minutes }) =>
      write(() => {
        inspectorOn();
        if (!reason.trim()) throw new AdminApiError("invalid", "A reason is required", { status: 400 });
        if (scope === "space") spaceById(target);
        const length = Math.min(Math.max(minutes, 5), inspector().maxMinutes);
        const now = Date.now();
        const me = options.viewer ?? team.find((m) => m.isSuper)!.did;
        const grant = { id: `grant-${grants.length + 1}`, userDid: me, scope, target, reason: reason.trim(), createdAt: new Date(now).toISOString(), expiresAt: new Date(now + length * 60_000).toISOString() };
        grants.push(grant);
        return { ...grant };
      }),

    endAccess: (grantId) =>
      write(() => {
        const grant = grants.find((g) => g.id === grantId);
        if (!grant) throw new AdminApiError("not-found", "Access grant not found", { status: 404 });
        grant.revoked = true;
      }),

    listSpaceRecords: (id, query = {}) =>
      read(() => {
        inspectorOn();
        spaceById(id);
        const live = liveGrants();
        const covered = live.some((g) => g.scope === "space" && g.target === id) || (query.repo !== undefined && live.some((g) => g.scope === "account" && g.target === query.repo));
        if (!covered) throw grantRequired();
        const matching = spaceRecords.get(id)!.filter((r) => (!query.collection || r.collection === query.collection) && (!query.repo || r.did === query.repo));
        const page = pageOf(matching, query.cursor, query.limit ?? 20);
        return { records: structuredClone(page.items), cursor: page.cursor };
      }),

    spaceBlob: (id, cid) =>
      read(() => {
        inspectorOn();
        const live = liveGrants();
        const authors = spaceRecords.get(spaceById(id).id)!.filter((r) => JSON.stringify(r.value).includes(cid)).map((r) => r.did);
        if (!live.some((g) => g.scope === "space" && g.target === id) && !live.some((g) => g.scope === "account" && authors.includes(g.target))) throw grantRequired();
        if (authors.length === 0) throw new AdminApiError("not-found", "Blob not found in this space", { status: 404 });
        return new Blob([FIXTURE_BLOB_SVG], { type: "image/svg+xml" });
      }),

    listAccountSpaces: (did) =>
      read(() => {
        inspectorOn();
        return spaces
          .filter((space) => spaceAccounts(space).has(did))
          .map((space) => ({ space: structuredClone(space), recordCount: spaceRecords.get(space.id)!.filter((r) => r.did === did).length }));
      }),

    listAccountSpaceRecords: (did, query = {}) =>
      read(() => {
        inspectorOn();
        if (!liveGrants().some((g) => g.scope === "account" && g.target === did)) throw grantRequired();
        const all: AccountSpaceRecord[] = spaces.flatMap((space) => spaceRecords.get(space.id)!.filter((r) => r.did === did).map((r) => ({ ...r, spaceId: space.id, spaceUri: space.uri })));
        all.sort((a, b) => b.indexedAt.localeCompare(a.indexedAt));
        const page = pageOf(all, query.cursor, query.limit ?? 20);
        return { records: structuredClone(page.items), cursor: page.cursor };
      }),

    getSpaceIdentity: (id) => read(() => structuredClone(spaceIdentityOf(id))),

    getSpaceHandoff: (id) => read(() => structuredClone(handoffOf(id))),

    spaceIdentity: fixtureSpaceIdentity(write, spaceIdentityOf, handoffOf, settings),

    getServiceIdentity: () => read(() => (untouched ? null : { ...identity })),

    // HappyView's setup steps, with its guards: a step after completion is a
    // 403, a did:plc registers once, the rotation key exports only before completion.
    identitySetup: {
      status: () =>
        read(() => ({
          mode: untouched ? null : (identity.mode as IdentityMode),
          configured: identity.mode === "not_exposed" ? false : identity.did !== null || identity.mode === "did_web",
          plcVerified: plcListed,
          complete: identity.setupComplete,
          attach: identity.mode === "attach_account" ? { signedIn: attachSignedIn, codeRequested: attachCodeSent } : undefined,
          didWeb: { hosts: webHosts(), chosen: identity.mode === "did_web" ? webChosen : null },
        })),
      checkDidWebHost: (host) =>
        write(() => {
          if (!webHosts().some((h) => h.host === host)) return { ok: false as const, reason: `${host} isn't one of this instance's domains.` };
          const problem = webReaches(host);
          return problem ? { ok: false as const, reason: problem } : { ok: true as const };
        }),
      changeMode: (next, attachedAccountDid, guard) =>
        write(() => {
          // Checked before anything changes, as the instance does (spaces-fix's contract).
          if (guard?.expectedMode && guard.expectedMode !== identity.mode) throw new AdminApiError("invalid", "Someone else changed the identity since this page read it. Look at it again before changing it.", { status: 409, code: "identity changed" });
          const host = guard?.didWebHost;
          if (next === "did_web" && host) {
            if (!webHosts().some((h) => h.host === host)) throw new AdminApiError("invalid", `${host} isn't one of this instance's domains.`, { status: 400 });
            const problem = webReaches(host);
            if (problem) throw new AdminApiError("invalid", problem, { status: 400 });
            // The same domain again changes nothing; another needs the DID typed, and keeps the key and setup.
            if (identity.mode === "did_web" && webChosen === host) return;
            // A did:web from before takes a domain without starting over (asked of spaces-fix, Dec 3).
            if (identity.mode === "did_web" && webChosen === null) {
              webChosen = host;
              identity = { ...identity, did: `did:web:${host.replace(/:/g, "%3A")}`, updatedAt: new Date().toISOString() };
              return;
            }
            if (identity.mode === "did_web" && webChosen) {
              if (guard?.confirmDid !== identity.did) throw new AdminApiError("invalid", `${identity.did} stops resolving: apps that know this instance by it lose it.`, { status: 409, code: "confirm" });
              webChosen = host;
              identity = { ...identity, did: `did:web:${host.replace(/:/g, "%3A")}`, updatedAt: new Date().toISOString() };
              return;
            }
          }
          const leavingChosenWeb = identity.mode === "did_web" && webChosen !== null && next !== "did_web";
          if ((identity.mode === "did_plc" || identity.mode === "attach_account" || leavingChosenWeb) && identity.did && guard?.confirmDid !== identity.did) {
            throw new AdminApiError("invalid", "The old DID stays registered at plc.directory. Type the current DID to confirm.", { status: 409, code: "confirm" });
          }
          if (next === "attach_account" && !attachedAccountDid?.startsWith("did:")) throw new AdminApiError("invalid", "Choose the account to attach.", { status: 400 });
          attachSignedIn = false;
          attachCodeSent = false;
          attachStates.clear();
          untouched = false;
          identity = {
            mode: next,
            did: next === "did_web" ? `did:web:${(host ?? "cartridge.happyview.dev").replace(/:/g, "%3A")}` : null,
            attachedAccountDid: next === "attach_account" ? attachedAccountDid! : null,
            setupComplete: false,
            updatedAt: new Date().toISOString(),
          };
          plcListed = false;
          webChosen = next === "did_web" ? (host ?? null) : null;
        }),
      registerPlc: () =>
        write(() => {
          incomplete();
          if (identity.mode !== "did_plc") throw new AdminApiError("invalid", "Only a did:plc registers.", { status: 400 });
          // Idempotent, as spaces-fix's route is: the DID this setup registered.
          identity.did ??= "did:plc:fixturefixturefixturefix";
          return { did: identity.did };
        }),
      rotationKey: () =>
        read(() => {
          incomplete();
          if (identity.mode !== "did_plc") throw new AdminApiError("invalid", "Only a did:plc has a rotation key.", { status: 400 });
          return new Blob([new Uint8Array(32)], { type: "application/octet-stream" });
        }),
      didDocument: () => read(() => fixtureDidDocument(identity.did, currentEntries())),
      publishedDidDocument: () =>
        read(() => {
          if (identity.mode !== "did_web") throw new AdminApiError("not-found", "DID document only served in did:web mode", { status: 404 });
          return fixtureDidDocument(identity.did, currentEntries());
        }),
      attachSignIn: (handleOrDid, returnTo, options) =>
        read(() => {
          if (!(options?.reauth && identity.mode === "attach_account")) incomplete();
          void handleOrDid;
          const state = `fixture-${++attachCount}`;
          attachStates.add(state);
          return { url: `${returnTo}${returnTo.includes("?") ? "&" : "?"}attach_state=${encodeURIComponent(state)}`, state };
        }),
      attachConfirm: (state) =>
        write(() => {
          // Once only, and only a state this instance handed out.
          if (!attachStates.delete(state)) throw new AdminApiError("invalid", "That sign-in has expired. Sign in again.", { status: 400 });
          attachSignedIn = true;
        }),
      requestPlcToken: () =>
        write(() => {
          incomplete();
          if (identity.mode !== "attach_account") throw new AdminApiError("invalid", "Only an attached account takes a code.", { status: 400 });
          attachCodeSent = true;
        }),
      submitPlcToken: (token) =>
        write(() => {
          incomplete();
          if (token.trim().length < 5) throw new AdminApiError("invalid", "That code wasn't accepted.", { status: 400 });
          identity.did = identity.attachedAccountDid;
          plcListed = true;
        }),
      checkPlc: () => read(() => plcListed),
      complete: () =>
        write(() => {
          incomplete();
          identity.setupComplete = true;
        }),
    },

    listServiceEntries: () => read(() => currentEntries()),

    resolveIdentity: (identifier, options) =>
      read(() => {
        const value = identifier.trim().replace(/^@/, "");
        // A DID the fixtures know resolves to its handle, as the instance's own lookup would.
        if (value.startsWith("did:")) {
          const user = team.find((u) => u.did === value);
          const handle = value === HAPPYPROTO.did ? HAPPYPROTO.handle : (user?.handle ?? null);
          const displayName = options?.profile ? FIXTURE_DISPLAY_NAMES[value] : undefined;
          return { did: value, handle, ...(displayName ? { displayName } : {}) };
        }
        if (!value.includes(".")) throw new AdminApiError("invalid", `${value} isn't a DID or a handle.`, { status: 400 });
        return { did: `did:plc:${value.replace(/[^a-z0-9]/g, "").padEnd(24, "a").slice(0, 24)}`, handle: value };
      }),

    createServiceEntry: (input) =>
      write(() => {
        const fragment = input.fragment.trim().startsWith("#") ? input.fragment.trim() : `#${input.fragment.trim()}`;
        // As HappyView's UNIQUE(fragment_id) does.
        if (currentEntries().some((e) => e.fragment === fragment)) throw new AdminApiError("invalid", `${fragment} is already in the DID document.`, { status: 409 });
        extraEntries.push({ id: `se-${extraEntries.length + 10}`, fragment, type: input.type.trim(), access: "all" });
      }),

    serviceEntryXrpcs: (id) => read(() => [...services].filter(([, list]) => list.some((e) => e.id === id)).map(([nsid]) => nsid).sort()),
    setServiceEntryAccess: (id, access) =>
      write(() => {
        const all = [...[...services.values()].flat(), ...extraEntries].filter((e) => e.id === id);
        if (all.length === 0) throw new AdminApiError("not-found", `service entry ${id} not found`, { status: 404 });
        for (const e of all) e.access = access;
      }),
    bindServiceEntryXrpcs: (id, add, remove) =>
      write(() => {
        const entry = [...[...services.values()].flat(), ...extraEntries].find((e) => e.id === id);
        if (!entry) throw new AdminApiError("not-found", `service entry ${id} not found`, { status: 404 });
        for (const nsid of add) {
          const list = services.get(nsid) ?? [];
          if (!list.some((e) => e.id === id)) services.set(nsid, [...list, entry]);
        }
        for (const nsid of remove) services.set(nsid, (services.get(nsid) ?? []).filter((e) => e.id !== id));
      }),

    syncPlc: () =>
      write(() => {
        if (identity.mode !== "did_plc" || !identity.did) throw new AdminApiError("invalid", "Only a registered did:plc syncs this way.", { status: 400 });
      }),
    requestSyncCode: () =>
      write(() => {
        if (identity.mode !== "attach_account") throw new AdminApiError("invalid", "Only an attached account takes a code.", { status: 400 });
      }),
    submitSyncCode: (token) =>
      write(() => {
        if (token.trim().length < 5) throw new AdminApiError("invalid", "That code wasn't accepted.", { status: 400 });
      }),

    deleteServiceEntry: (id) =>
      write(() => {
        removedEntries.add(id);
      }),

    listVerificationMethods: () => read(() => (mode === "empty" ? [] : methods.map((m) => ({ ...m })))),
    createVerificationMethod: (name) =>
      write(() => {
        const fragment = `#${name.replace(/^#/, "")}`;
        if (!/^#[A-Za-z0-9_]+$/.test(fragment)) throw new AdminApiError("invalid", "fragment_id must contain only alphanumeric characters and underscores after '#'", { status: 400 });
        if (methods.some((m) => m.fragment === fragment)) throw new AdminApiError("invalid", `${fragment} already exists.`, { status: 409 });
        const method = { id: `vm${methods.length + 1}`, fragment, keyType: "Multikey", publicKey: `zDnae${Math.random().toString(36).slice(2).padEnd(44, "x")}`, createdAt: new Date().toISOString() };
        methods.push(method);
        return { ...method };
      }),
    deleteVerificationMethod: (name) =>
      write(() => {
        const at = methods.findIndex((m) => m.fragment === `#${name.replace(/^#/, "")}`);
        if (at < 0) throw new AdminApiError("not-found", "verification method not found", { status: 404 });
        methods.splice(at, 1);
      }),

    listIngestMetrics: (window) =>
      read(() => {
        if (mode === "empty") return { enabled: true, rows: [] };
        const scale = window === "1h" ? 1 / 24 : window === "7d" ? 7 : window === "30d" ? 30 : 1;
        return { enabled: true, rows: [
          { collection: `${NS}.game`, action: "create", records: Math.round(26_200 * scale), perSecond: 41.8, p50Ms: 1.7, p95Ms: 4.9, scriptShare: 0.36, failed: Math.round(12 * scale) },
          { collection: `${NS}.game`, action: "update", records: Math.round(2_400 * scale), perSecond: 2.5, p50Ms: 1.2, p95Ms: 3.1, scriptShare: 0, failed: 0 },
          { collection: `${NS}.game`, action: "delete", records: Math.round(310 * scale), perSecond: 0.1, p50Ms: 0.9, p95Ms: 2.2, scriptShare: 0.22, failed: 0 },
          { collection: "app.bsky.actor.profile", action: "create", records: Math.round(1_410 * scale), perSecond: 0.02, p50Ms: 0.6, p95Ms: 1.4, scriptShare: null, failed: 0 },
        ] };
      }),

    getTotals: () =>
      read(() => {
        const counted = (mode === "empty" ? [] : lexicons).filter((l) => l.recordCount !== undefined);
        return {
          records: counted.reduce((n, l) => n + (l.recordCount ?? 0), 0),
          collections: counted.length,
          byCollection: counted.map((l) => ({ collection: l.nsid, count: l.recordCount ?? 0 })),
        };
      }),

    // A steady day with a busier evening, and a backfill burst two days ago, so the charts have shape.
    getRequestSeries: (query) => read(() => fixtureSeries(query, mode, (i, hour) => {
      const q = Math.round(1800 + 900 * Math.sin((hour - 6) / 24 * 2 * Math.PI) + ((i * 7919) % 400));
      return { query: q, procedure: Math.round(q * 0.08), other: Math.round(q * 0.02) };
    })),
    getDeliveredSeries: (query) => read(() => fixtureSeries(query, mode, (i, hour, ago) => ({
      live: Math.round(1100 + 500 * Math.sin((hour - 4) / 24 * 2 * Math.PI) + ((i * 3571) % 300)),
      ...(ago >= 48 && ago < 54 ? { backfill: 24_000 } : {}),
      ...(i % 17 === 0 ? { retry: 40 } : {}),
    }))),

    listDeadLetters: (query = {}) =>
      read(() => {
        const status = query.status ?? "unresolved";
        const list = (mode === "empty" ? [] : deadLetters).filter(
          (d) => (status === "all" || (status === "resolved") === Boolean(d.resolvedAt)) && (!query.collection || d.collection === query.collection),
        );
        const page = pageOf(list, query.cursor, query.limit ?? 25);
        return { deadLetters: page.items.map(({ record: _record, ...d }) => d), cursor: page.cursor };
      }),

    getDeadLetter: (id) =>
      read(() => {
        const letter = deadLetters.find((d) => d.id === id);
        if (!letter) throw new AdminApiError("not-found", "No dead letter with that id.", { status: 404 });
        return structuredClone(letter);
      }),

    countDeadLetters: () => read(() => (mode === "empty" ? 0 : deadLetters.filter((d) => !d.resolvedAt).length)),

    retryDeadLetter: (id) => write(() => deadLetterAction("retry", id)),
    reindexDeadLetter: (id) => write(() => deadLetterAction("reindex", id)),
    dismissDeadLetter: (id) => write(() => deadLetterAction("dismiss", id)),

    bulkDeadLetters: (action, target) =>
      write((): BulkOutcome => {
        const ids = "ids" in target ? target.ids : deadLetters.filter((d) => !d.resolvedAt && (!target.collection || d.collection === target.collection)).map((d) => d.id);
        const errors: string[] = [];
        for (const id of ids) {
          try {
            deadLetterAction(action, id);
          } catch (cause) {
            errors.push(cause instanceof Error ? cause.message : String(cause));
          }
        }
        if (action === "dismiss") return { succeeded: "ids" in target ? ids.length : null, failed: 0, firstError: null };
        return { succeeded: ids.length - errors.length, failed: errors.length, firstError: errors[0] ?? null };
      }),

    listScriptMetrics: (window) => read(() => ({ enabled: true, scripts: mode === "empty" ? [] : metricsFor(scripts, window) })),
    getScriptSeries: (trigger, window, step) =>
      read(() => {
        const row = mode === "empty" ? undefined : metricsFor(scripts, window).find((r) => r.trigger === trigger);
        return row ? seriesFor(row, window, step) : null;
      }),

    listProjectEdits: () =>
      read((): ProjectEdit[] | null => {
        if (mode === "empty") return null;
        const edits: ProjectEdit[] = [
          ...lexicons.flatMap((l) =>
            l.source === "project" && l.editedSinceDeploy && l.path
              ? [{ kind: "lexicon" as const, id: l.nsid, path: l.path, key: [], ...l.editedSinceDeploy, exists: true }]
              : [],
          ),
          ...scripts.flatMap((sc) =>
            sc.source === "project" && sc.editedSinceDeploy && sc.path
              ? [{ kind: "script" as const, id: sc.id, path: sc.path, key: [], ...sc.editedSinceDeploy, exists: true }]
              : [],
          ),
          ...removedFromProject,
        ];
        return edits.sort((a, b) => b.at.localeCompare(a.at));
      }),

    listTeam: () => read(() => (mode === "empty" ? [] : team.map((m) => ({ ...m, permissions: [...m.permissions] })))),

    getCaller: () =>
      read(() => {
        const me = options.viewer ? team.find((m) => m.did === options.viewer) : team.find((m) => m.isSuper);
        if (!me) throw new AdminApiError("forbidden", "Not a user of this instance.", { status: 403 });
        return { did: me.did, isSuper: me.isSuper, permissions: me.isSuper ? permissionCatalog().map((p) => p.key as string) : [...me.permissions] };
      }),

    listLabelers: () => read(() => (mode === "empty" ? [] : [...labelers].map(([did, l]) => ({ did, ...l })))),

    listPlugins: () =>
      read(() => ({ plugins: mode === "empty" ? [] : installed.map((p) => structuredClone(p)), encryptionConfigured: true })),

    listPluginCatalogue: () => read(() => (mode === "empty" ? [] : catalogue.map((p) => structuredClone(p)))),

    previewPlugin: (origin) =>
      read(() => {
        if ("url" in origin) {
          if (!/^https?:\/\//.test(origin.url)) throw new AdminApiError("invalid", "Couldn't read that manifest.", { status: 400 });
          const known = manifests.get(origin.url);
          if (known) return structuredClone(known);
          return { id: "custom-plugin", name: "Custom plugin", version: "0.1.0", description: "Installed from a manifest URL.", type: "library", namespace: "custom", requiredSecrets: [], dependencies: [], allowedHosts: [], capabilities: { declared: [{ name: "log", risk: "low", description: "Write to the event log." }], requiredByImports: [], undeclared: [] }, lexicons: [], sha256: "ab".repeat(32), previewDigest: null };
        }
        const project = catalogue.find((c) => c.publisherDid === origin.registry.did && c.id === origin.registry.name);
        if (!project) throw new AdminApiError("not-found", "The registry doesn't list that plugin.", { status: 404 });
        const channel = origin.registry.channel ?? "latest";
        const version = origin.registry.version ?? project.channels[channel]?.version ?? project.latestVersion ?? "0.0.0";
        return {
          id: project.id,
          name: project.name,
          version,
          description: project.description,
          type: project.type,
          namespace: project.id,
          requiredSecrets: project.id === "steam" ? [{ key: "STEAM_API_KEY", name: "Steam API key", description: "From your Steam developer account." }] : [],
          dependencies: [],
          allowedHosts: [],
          capabilities: project.id === "steam"
            ? { declared: [{ name: "network:request:defined", risk: "medium", description: "Make HTTP requests to the hosts you allow." }, { name: "secrets:read", risk: "high", description: "Read its own secrets." }], requiredByImports: [], undeclared: [] }
            : { declared: [{ name: "log", risk: "low", description: "Write to the event log." }], requiredByImports: [], undeclared: [] },
          lexicons: [],
          sha256: "cd".repeat(32),
          previewDigest: null,
          registry: { did: project.publisherDid ?? "", name: project.id, channel, version, state: project.channels[channel]?.state ?? "active" },
        };
      }),

    installPlugin: (origin, accepted) =>
      write(() => {
        const id = "url" in origin ? "custom-plugin" : origin.registry.name;
        if (installed.some((p) => p.id === id)) throw new AdminApiError("invalid", "That plugin is already installed.", { status: 409 });
        const project = "url" in origin ? undefined : catalogue.find((c) => c.id === id);
        const plugin = {
          id,
          name: project?.name ?? "Custom plugin",
          version: "url" in origin ? "0.1.0" : (origin.registry.expectedVersion ?? project?.latestVersion ?? "0.0.0"),
          description: project?.description ?? null,
          type: project?.type ?? "library",
          namespace: id,
          source: "url",
          url: "url" in origin ? origin.url : null,
          iconUrl: null,
          bannerUrl: null,
          sha256: "url" in origin ? (origin.sha256 ?? null) : null,
          loaded: true,
          beyondConsent: [],
          recordScripts: [],
          requiredSecrets: id === "steam" ? [{ key: "STEAM_API_KEY", name: "Steam API key", description: "From your Steam developer account." }] : [],
          secretsConfigured: id !== "steam",
          loadedAt: new Date().toISOString(),
          updateAvailable: false,
          latestVersion: project?.latestVersion ?? null,
          latestInstallable: true,
          pendingReleases: [],
          registry: project ? { did: project.publisherDid, name: project.id, channel: "latest", installedState: "active", installedReason: null, channelState: "active", unresolved: false } : null,
          dependencies: [],
          allowedHosts: [],
          capabilities: { declared: accepted.capabilities.map((name) => ({ name, risk: name.startsWith("secrets") ? "high" : name.startsWith("network") ? "medium" : "low", description: name })), requiredByImports: [], undeclared: [] },
          lexicons: [],
          droppedLexicons: [],
          shippedLexicons: [],
          hooks: [],
        };
        installed.push(plugin);
        return structuredClone(plugin);
      }),

    reloadPlugin: (id, input = {}) =>
      write(() => {
        const plugin = installed.find((p) => p.id === id);
        if (!plugin) throw new AdminApiError("not-found", "No such plugin.", { status: 404 });
        // As HappyView: no accepted capabilities accepts none.
        const accepted = new Set(input.accepted?.capabilities ?? []);
        // A URL install reloads its manifest as it is now.
        const manifest = plugin.url ? manifests.get(plugin.url) : undefined;
        const declared = manifest ? manifest.capabilities.declared : plugin.capabilities.declared;
        const missing = declared.filter((c) => !accepted.has(c.name));
        if (missing.length) throw new AdminApiError("invalid", `capability consent missing: ${missing.map((c) => c.name).join(", ")}`, { status: 400 });
        const project = catalogue.find((c) => c.id === id);
        if (input.registry?.channel && plugin.registry) plugin.registry.channel = input.registry.channel;
        if (input.registry) {
          const target = input.registry.version ?? (input.registry.channel ? project?.channels[input.registry.channel]?.version : plugin.latestVersion) ?? plugin.version;
          if (input.registry.expectedVersion && input.registry.expectedVersion !== target) throw new AdminApiError("invalid", "The version moved since you looked. Check again.", { status: 409 });
          plugin.version = target;
          plugin.updateAvailable = false;
          plugin.pendingReleases = [];
        }
        if (manifest) {
          plugin.version = manifest.version;
          plugin.allowedHosts = [...manifest.allowedHosts];
          plugin.capabilities = structuredClone(manifest.capabilities);
          plugin.shippedLexicons = manifest.lexicons.map((l) => ({ ...l, status: "owned" as const }));
          plugin.lexicons = manifest.lexicons.map((l) => l.id);
        }
        plugin.loaded = true;
        plugin.beyondConsent = [];
        plugin.loadedAt = new Date().toISOString();
        return structuredClone(plugin);
      }),

    checkPluginUpdate: (id) =>
      write(() => {
        const plugin = installed.find((p) => p.id === id);
        if (!plugin) throw new AdminApiError("not-found", "No such plugin.", { status: 404 });
        return structuredClone(plugin);
      }),

    removePlugin: (id, { force = false, lexicons = {} } = {}) =>
      write(() => {
        const index = installed.findIndex((p) => p.id === id);
        if (index === -1) throw new AdminApiError("not-found", "No such plugin.", { status: 404 });
        const dependents = installed.filter((p) => p.dependencies.some((d) => d.id === id)).map((p) => p.id);
        if (dependents.length && !force) {
          throw new AdminApiError("invalid", `Other plugins depend on it: ${dependents.join(", ")}.`, {
            status: 409,
            code: "HasDependents",
            issues: dependents.map((d) => ({ path: d, message: "depends on it", severity: "error" as const })),
          });
        }
        const removed = [id, ...(force ? dependents : [])];
        const undecided = installed.filter((p) => removed.includes(p.id)).flatMap((p) => installedLexicons(p).filter((l) => !lexicons[l]));
        if (undecided.length) {
          throw new AdminApiError("invalid", `Choose whether to keep or remove ${undecided.join(", ")}.`, {
            status: 409,
            code: "LexiconsUndecided",
            issues: undecided.map((l) => ({ path: l, message: "needs a choice", severity: "error" as const })),
          });
        }
        for (const r of removed) installed.splice(installed.findIndex((p) => p.id === r), 1);
        return { removed };
      }),

    getPluginSecrets: (id) =>
      read(() => {
        const plugin = installed.find((p) => p.id === id);
        if (!plugin) throw new AdminApiError("not-found", "No such plugin.", { status: 404 });
        return Object.fromEntries(plugin.requiredSecrets.map((s) => [s.key, plugin.secretsConfigured ? "********" : ""]));
      }),

    setPluginSecrets: (id, secrets) =>
      write(() => {
        const plugin = installed.find((p) => p.id === id);
        if (!plugin) throw new AdminApiError("not-found", "No such plugin.", { status: 404 });
        plugin.secretsConfigured = plugin.requiredSecrets.every((s) => (secrets[s.key] ?? "") !== "");
      }),

    getPluginAllowedHosts: (id) => read(() => [...(operatorHosts.get(id) ?? [])]),

    setPluginAllowedHosts: (id, hosts) =>
      write(() => {
        const plugin = installed.find((p) => p.id === id);
        if (!plugin) throw new AdminApiError("not-found", "No such plugin.", { status: 404 });
        if (!plugin.capabilities.declared.some((c) => c.name === "network:request:defined")) {
          throw new AdminApiError("invalid", "This plugin doesn't declare network:request:defined.", { status: 400 });
        }
        for (const host of hosts) if (!/^(\*\.)?[a-z0-9.-]+$/i.test(host)) throw new AdminApiError("invalid", `${host} isn't a host name.`, { status: 400 });
        operatorHosts.set(id, [...hosts]);
      }),

    releaseDroppedLexicons: (id, lexicons) =>
      write(() => {
        const plugin = installed.find((p) => p.id === id);
        if (!plugin) throw new AdminApiError("not-found", "No such plugin.", { status: 404 });
        if (Object.keys(lexicons).length === 0) throw new AdminApiError("invalid", "name at least one lexicon in keep_lexicons or remove_lexicons", { status: 400 });
        plugin.droppedLexicons = plugin.droppedLexicons.filter((l) => !lexicons[l]);
      }),

    getPluginSettings: (id) =>
      read(() => {
        const plugin = installed.find((p) => p.id === id);
        if (!plugin?.loaded) return { definitions: [], stored: {} };
        return structuredClone(pluginSettings.get(id) ?? { definitions: [], stored: {} });
      }),

    setPluginSettings: (id, values) =>
      write(() => {
        const settings = pluginSettings.get(id);
        if (!settings) throw new AdminApiError("invalid", "This plugin declares no settings.", { status: 400 });
        for (const d of settings.definitions) {
          const value = values[d.key];
          if (d.type === "number" && value != null && (typeof value !== "number" || (d.min != null && value < d.min) || (d.max != null && value > d.max))) {
            throw new AdminApiError("invalid", `${d.key} must be a number from ${d.min} to ${d.max}`, { status: 400 });
          }
          if (d.type === "enum" && value != null && !d.options.includes(String(value))) throw new AdminApiError("invalid", `${d.key} must be one of ${d.options.join(", ")}`, { status: 400 });
        }
        settings.stored = Object.fromEntries(Object.entries(values).filter(([, v]) => v != null));
        return structuredClone(settings);
      }),

    listPublishingRules: () =>
      read(() =>
        mode === "empty"
          ? []
          : rules.map((r) => {
              const target = targetFor(r.targetKind, r.linkedRepoId);
              return {
                id: r.id,
                pattern: r.pattern,
                autoPublish: r.autoPublish,
                linkedRepoId: r.linkedRepoId,
                target: { kind: target.kind, did: target.did, handle: target.handle, available: target.available, reason: target.reason },
                lexicons: lexicons.filter((l) => l.source !== "network" && ruleCovers(r.pattern, l.nsid)).length,
              };
            }),
      ),

    listPublishTargets: () => read(() => publishTargets().map((t) => ({ ...t }))),

    listOrphanedPublications: () => read(() => (mode === "empty" ? [] : orphans.map((o) => ({ ...o })))),

    unpublishLexicon: (nsid) =>
      write(() => {
        const index = orphans.findIndex((o) => o.nsid === nsid);
        if (index !== -1) return void orphans.splice(index, 1);
        const lexicon = find(nsid);
        if (!lexicon.publication?.publishedAt) throw new AdminApiError("invalid", `${nsid} isn't published.`, { status: 400 });
        lexicon.publication = { ...lexicon.publication, status: "withdrawn", publishedAt: undefined, publishedTo: undefined };
      }),

    createPublishingRule: (input) =>
      write(() => {
        if (rules.some((r) => r.pattern === input.pattern)) throw new AdminApiError("invalid", "A rule for that pattern already exists.", { status: 409 });
        if (input.targetKind === "linked_repo" && !input.linkedRepoId) throw new AdminApiError("invalid", "Choose the linked repo to publish to.", { status: 400 });
        rules.push({ id: `r${Date.now()}`, pattern: input.pattern, targetKind: input.targetKind, linkedRepoId: input.linkedRepoId ?? null, autoPublish: input.autoPublish ?? false });
      }),

    updatePublishingRule: (id, input) =>
      write(() => {
        const rule = rules.find((r) => r.id === id);
        if (!rule) throw new AdminApiError("not-found", "No such rule.", { status: 404 });
        if (input.targetKind) {
          rule.targetKind = input.targetKind;
          rule.linkedRepoId = input.targetKind === "linked_repo" ? (input.linkedRepoId ?? null) : null;
        }
        if (input.autoPublish !== undefined) rule.autoPublish = input.autoPublish;
      }),

    deletePublishingRule: (id) =>
      write(() => {
        const index = rules.findIndex((r) => r.id === id);
        if (index === -1) throw new AdminApiError("not-found", "No such rule.", { status: 404 });
        rules.splice(index, 1);
      }),

    listApiClients: () => read(() => (mode === "empty" ? [] : apiClients.map((c) => ({ ...c })))),

    // HAP-623 (happyview#612), as the instance does them.
    pageApiClients: (query) =>
      read(() =>
        pageList(
          mode === "empty" ? [] : apiClients.map((c) => ({ ...c })),
          query,
          (c) => [c.name, c.key, c.clientIdUrl, c.clientUri],
          { client_type: (c, v) => c.type === v, active: (c, v) => String(c.active) === v },
          { name: (c) => c.name.toLowerCase(), client_type: (c) => c.type, created_at: (c) => c.createdAt },
          "name",
        ),
      ),

    listOAuthKeys: () => read(() => (mode === "empty" ? [] : oauthKeys.map((k) => ({ ...k })))),

    rotateOAuthKey: (immediate) =>
      write(() => {
        const pending = oauthKeys.find((k) => k.status === "pending");
        const current = oauthKeys.find((k) => k.status === "current");
        if (!immediate) {
          if (pending) return { kid: pending.kid, status: "pending", activatesAt: pending.activatesAt, orphanedSessions: 2 };
          const key: OAuthKey = { kid: crypto.randomUUID(), status: "pending", createdAt: new Date().toISOString(), activatesAt: new Date(Date.now() + 75 * MINUTE).toISOString(), sessionCount: 0 };
          oauthKeys.unshift(key);
          return { kid: key.kid, status: "pending", activatesAt: key.activatesAt, orphanedSessions: 2 };
        }
        const next = pending ?? { kid: crypto.randomUUID(), status: "current" as const, createdAt: new Date().toISOString(), activatesAt: null, sessionCount: 0 };
        if (current) current.status = "retiring";
        next.status = "current";
        next.activatesAt = null;
        if (!pending) oauthKeys.unshift(next);
        return { kid: next.kid, status: "current", activatesAt: null, orphanedSessions: 2 };
      }),

    revokeOAuthKey: (kid) =>
      write(() => {
        const key = oauthKeys.find((k) => k.kid === kid);
        if (!key) throw new AdminApiError("not-found", "No key with that kid belongs to this instance.", { status: 404 });
        if (key.status === "current") throw new AdminApiError("invalid", "The current key can't be revoked. Rotate immediately first, then revoke the retiring key.", { status: 400 });
        key.status = "revoked";
        return { sessionsDestroyed: key.sessionCount };
      }),

    listClientSecrets: (clientId) =>
      read(() => {
        clientNamed(clientId);
        return (clientSecrets.get(clientId) ?? []).map((s) => ({ ...s }));
      }),

    addClientSecret: (clientId, label) =>
      write(() => {
        clientNamed(clientId);
        const trimmed = label.trim();
        if (!trimmed || trimmed.length > 100) throw new AdminApiError("invalid", "A label is 1 to 100 characters.", { status: 400 });
        const hex = Array.from({ length: 32 }, () => "0123456789abcdef"[Math.floor(Math.random() * 16)]).join("");
        const secret: ClientSecret = { id: crypto.randomUUID(), label: trimmed, createdAt: new Date().toISOString(), lastUsedAt: null, revokedAt: null };
        clientSecrets.set(clientId, [secret, ...(clientSecrets.get(clientId) ?? [])]);
        return { secret: { ...secret }, value: `hvs_${hex}` };
      }),

    revokeClientSecret: (clientId, secretId) =>
      write(() => {
        clientNamed(clientId);
        const secrets = clientSecrets.get(clientId) ?? [];
        const secret = secrets.find((s) => s.id === secretId);
        if (!secret) throw new AdminApiError("not-found", `api client '${clientId}' has no secret '${secretId}'`, { status: 404 });
        const alreadyRevoked = secret.revokedAt !== null;
        secret.revokedAt ??= new Date().toISOString();
        return { alreadyRevoked, activeSecrets: secrets.filter((s) => s.revokedAt === null).length };
      }),

    listClientSigningKeys: (clientId) =>
      read(() => {
        clientNamed(clientId);
        return { keys: keysOf(clientId).map((k) => ({ ...k })), jwksUri: jwksUri(clientId) };
      }),

    generateClientSigningKey: (clientId) =>
      write(() => {
        clientNamed(clientId);
        const keys = keysOf(clientId);
        const current = keys.find((k) => k.status === "current") ?? newKey("current");
        if (!keys.includes(current)) keys.unshift(current);
        return { kid: current.kid, jwksUri: jwksUri(clientId) };
      }),

    rotateClientSigningKey: (clientId, takeover) =>
      write(() => {
        clientNamed(clientId);
        const keys = keysOf(clientId);
        const current = keys.find((k) => k.status === "current");
        const pending = keys.find((k) => k.status === "pending");
        if (takeover === "staged") {
          const key = pending ?? newKey("pending");
          if (!pending) keys.unshift(key);
          return { kid: key.kid, status: "pending", activatesAt: key.activatesAt, orphanedSessions: 3 };
        }
        const key = pending ?? newKey("current");
        if (current) current.status = "retiring";
        key.status = "current";
        key.activatesAt = null;
        if (!pending) keys.unshift(key);
        return { kid: key.kid, status: "current", activatesAt: null, orphanedSessions: 3 };
      }),

    revokeClientSigningKey: (clientId, kid) =>
      write(() => {
        clientNamed(clientId);
        const key = keysOf(clientId).find((k) => k.kid === kid);
        if (!key) throw new AdminApiError("not-found", "No key with that kid belongs to this client.", { status: 404 });
        if (key.status === "current") throw new AdminApiError("invalid", "The current key can't be revoked. Rotate immediately first, then revoke the retiring key.", { status: 400 });
        const sessionsDestroyed = key.status === "revoked" ? 0 : key.sessionCount;
        key.status = "revoked";
        return { sessionsDestroyed };
      }),

    removeClientSigningKeys: (clientId) =>
      write(() => {
        clientNamed(clientId);
        const live = keysOf(clientId).filter((k) => k.status !== "revoked");
        for (const key of live) key.status = "revoked";
        return { removed: live.length, sessionsDestroyed: live.reduce((sum, k) => sum + k.sessionCount, 0) };
      }),

    checkClientConfidentiality: (clientId) =>
      write(() => {
        const client = clientNamed(clientId);
        const signing = keysOf(clientId).some((k) => k.status === "current");
        const checkedAt = new Date().toISOString();
        return signing
          ? { confidential: true, reason: `${client.clientIdUrl} advertises private_key_jwt and this client's jwks_uri.`, checkedAt }
          : { confidential: false, reason: "This client has no signing key.", checkedAt };
      }),

    listDomains: () => read(() => (mode === "empty" ? [] : domains.map((d) => ({ ...d })))),

    addDomain: (url) =>
      write(() => {
        if (!/^https:\/\/[a-z0-9.-]+(:\d+)?$/i.test(url)) throw new AdminApiError("invalid", "Use an origin: https and a host, with no path or trailing slash.", { status: 400 });
        if (domains.some((d) => d.url === url)) throw new AdminApiError("invalid", "That domain is already registered.", { status: 400 });
        const now = new Date().toISOString();
        const domain = { id: `d-${Date.now()}`, url, primary: false, createdAt: now, updatedAt: now };
        domains.push(domain);
        return { ...domain };
      }),

    removeDomain: (id) =>
      write(() => {
        const index = domains.findIndex((d) => d.id === id);
        if (index === -1) throw new AdminApiError("not-found", "No such domain.", { status: 404 });
        if (domains[index]!.primary) throw new AdminApiError("invalid", "Make another domain primary first.", { status: 400 });
        domains.splice(index, 1);
      }),

    setPrimaryDomain: (id) =>
      write(() => {
        const domain = domains.find((d) => d.id === id);
        if (!domain) throw new AdminApiError("not-found", "No such domain.", { status: 404 });
        for (const d of domains) d.primary = d === domain;
      }),

    listLinkedRepos: () => read(() => (mode === "empty" ? [] : linkedRepos.map((r) => ({ ...r })))),

    pageLinkedRepos: (query) =>
      read(() =>
        pageList(
          mode === "empty" ? [] : linkedRepos.map((r) => ({ ...r })),
          query,
          (r) => [r.handle ?? "", r.did ?? "", r.reason ?? ""],
          { status: (r, v) => r.status === v },
          {
            handle: (r) => r.handle ?? undefined,
            status: (r) => r.status,
            created_at: (r) => r.createdAt,
            authorized_at: (r) => r.authorizedAt ?? undefined,
            last_refreshed_at: (r) => r.lastRefreshedAt ?? undefined,
          },
          "handle",
        ),
      ),

    createLinkedRepo: (input) =>
      write(() => {
        if (!input.scopes.trim()) throw new AdminApiError("invalid", "A grant needs scopes.", { status: 400 });
        if (input.handle && linkedRepos.some((r) => r.handle === input.handle || r.did === input.handle)) {
          throw new AdminApiError("invalid", "That account already has a grant.", { status: 409 });
        }
        const scopes = /(^|\s)atproto(\s|$)/.test(input.scopes) ? input.scopes.trim() : `atproto ${input.scopes.trim()}`;
        const repo: LinkedRepo = {
          id: `lr-${Date.now()}`,
          did: input.handle?.startsWith("did:") ? input.handle : null,
          handle: input.handle && !input.handle.startsWith("did:") ? input.handle : null,
          reason: input.reason ?? null,
          scopes,
          status: "pending",
          lastError: null,
          lastRefreshedAt: null,
          authorizedAt: null,
          createdBy: HAPPYPROTO.did,
          createdAt: new Date().toISOString(),
        };
        linkedRepos.unshift(repo);
        return { ...repo };
      }),

    authorizeLinkedRepo: (id) =>
      write(() => {
        const repo = linkedRepos.find((r) => r.id === id);
        if (!repo) throw new AdminApiError("not-found", "No such grant.", { status: 404 });
        if (!repo.did && !repo.handle) throw new AdminApiError("invalid", "An open grant has no account to authorize. Send an invite instead.", { status: 400 });
        return `https://pds.example.com/oauth/authorize?request_uri=urn%3Aietf%3Aparams%3Aoauth%3Arequest_uri%3Afixture`;
      }),

    mintLinkedRepoInvite: (id, expiresInSecs = 7 * 24 * 3600) =>
      write(() => {
        if (!linkedRepos.some((r) => r.id === id)) throw new AdminApiError("not-found", "No such grant.", { status: 404 });
        const hex = (n: number) => Array.from({ length: n }, () => "0123456789abcdef"[Math.floor(Math.random() * 16)]).join("");
        const token = hex(32);
        const expiresAt = new Date(Date.now() + expiresInSecs * 1000).toISOString();
        // The instance keeps only the token's hash; a stand-in here, unrelated to the token.
        invites.set(id, [...(invites.get(id) ?? []), { id: hex(64), expiresAt }]);
        return { url: `https://cartridge.happyview.dev/auth/linked-repo/start?token=${token}`, expiresAt };
      }),

    listLinkedRepoInvites: (id) => read(() => (invites.get(id) ?? []).map((i) => ({ ...i }))),

    revokeLinkedRepoInvite: (id, inviteId) =>
      write(() => {
        const list = invites.get(id) ?? [];
        if (!list.some((i) => i.id === inviteId)) throw new AdminApiError("not-found", "No such invite.", { status: 404 });
        invites.set(id, list.filter((i) => i.id !== inviteId));
      }),

    deleteLinkedRepo: (id) =>
      write(() => {
        const index = linkedRepos.findIndex((r) => r.id === id);
        if (index === -1) throw new AdminApiError("not-found", "No such grant.", { status: 404 });
        linkedRepos.splice(index, 1);
        invites.delete(id);
      }),

    listSettings: () => read(() => (mode === "empty" ? [] : [...settings.values()].map((v) => ({ ...v })))),

    knownPlanLimit: (limit) => knownLimits.get(limit),

    setFeatureFlag: (key, enabled) =>
      write(() => {
        settings.set(key, { key, value: enabled ? "true" : "false", source: "database" });
      }),

    setSetting: (key, value) =>
      write(() => {
        if (key === "script_metrics_enabled" && value !== "true" && value !== "false") {
          throw new AdminApiError("invalid", `${key} is "true" or "false".`, { status: 400 });
        }
        if (/_days$/.test(key) && !/^\d+$/.test(value)) throw new AdminApiError("invalid", `${key} must be a whole number of days, or 0 to keep forever.`, { status: 400 });
        // A Small plan's ceiling on retention, as HappyProto's instances refuse it (LimitReached).
        if (RETENTION_CEILED.includes(key) && (Number(value) === 0 || Number(value) > SMALL_PLAN.log_retention_days.max)) {
          knownLimits.set("log_retention_days", SMALL_PLAN.log_retention_days);
          throw new AdminApiError("forbidden", "Your Small plan keeps logs for at most 3 days.", {
            status: 403,
            code: "LimitReached",
            planLimit: SMALL_PLAN.log_retention_days,
          });
        }
        settings.set(key, { key, value, source: "database" });
      }),

    deleteSetting: (key) =>
      write(() => {
        const setting = settings.get(key);
        if (!setting || setting.source !== "database") throw new AdminApiError("not-found", `setting '${key}' not found`, { status: 404 });
        settings.delete(key);
      }),

    getDbInfo: () => read(() => ({ backend: "sqlite", serverMaxConnections: null, mainPoolSize: 32, backfillPoolSize: 16, restartRecommended: false })),

    getCallerBudgets: () =>
      read(() => {
        const chosen = settings.get("xrpc_caller_budgets")?.value === "per_caller" ? "per_caller" : "shared";
        return { chosen, effective: "shared", trustedProxies: false } as const;
      }),

    uploadLogo: async (file) => {
      const bytes = new Uint8Array(await file.arrayBuffer());
      return write(() => {
        if (!file.type.startsWith("image/")) throw new AdminApiError("invalid", "file must be an image", { status: 400 });
        if (bytes.length > 5 * 1024 * 1024) throw new AdminApiError("invalid", "logo must be 5MB or smaller", { status: 400 });
        let binary = "";
        for (const byte of bytes) binary += String.fromCharCode(byte);
        settings.set("logo_data", { key: "logo_data", value: btoa(binary), source: "database" });
        settings.set("logo_content_type", { key: "logo_content_type", value: file.type, source: "database" });
      });
    },

    removeLogo: () =>
      write(() => {
        settings.delete("logo_data");
        settings.delete("logo_content_type");
      }),

    listFeatureFlags: () =>
      read(() => [
        {
          key: "feature.spaces_enabled",
          name: "Permissioned Spaces",
          description: "Collaborative data spaces with granular permissions, membership, and invites.",
          enabled: settings.get("feature.spaces_enabled")?.value === "true",
        },
        {
          key: "feature.space_inspector_enabled",
          name: "Space inspector",
          description: "Lets admins look inside spaces this instance holds.",
          enabled: settings.get("feature.space_inspector_enabled")?.value !== "false",
        },
      ]),

    getDatabaseStatus: () =>
      read(() => ({
        backend: "sqlite",
        disk: { dbBytes: 48_318_382_080, walBytes: 412_090_368, dbFree: 211_106_232_320, tempFree: 211_106_232_320, sameFilesystem: true, dbPath: "/data/happyview.db", tempPath: "/data/tmp" },
        feasibility: { status: "ok" as const },
        vacuum: {
          requestedAt: vacuumRequestedAt,
          attemptStartedAt: null,
          completedAt: new Date(NOW - 45 * DAY).toISOString(),
          lastResult: { at: new Date(NOW - 45 * DAY).toISOString(), bytesBefore: 61_203_283_968, bytesAfter: 39_728_447_488, reclaimed: 21_474_836_480, error: null },
        },
        checkpoint: { at: new Date(NOW - 4 * MINUTE).toISOString(), busy: false, walFrames: 9_812, checkpointedFrames: 9_812 },
        checkpointIntervalSecs: 300,
        walCheckpointBytes: 1_073_741_824,
        pluginSqlMode: null,
      })),

    scheduleVacuum: (scheduled) =>
      write(() => {
        vacuumRequestedAt = scheduled ? new Date().toISOString() : null;
      }),

    retrainCompression: (collection) =>
      write(() => {
        const lexicon = lexicons.find((l) => l.nsid === collection);
        if (!lexicon || !lexicon.recordCount) throw new AdminApiError("not-found", "The instance holds no records in that collection.", { status: 404 });
        return { dictId: 4 };
      }),

    getJetstreamStatus: () =>
      read(() => {
        const now = Date.now();
        return {
          protocol: "v2" as const,
          host: "jetstream2.us-east.bsky.network",
          connected: true,
          compression: true,
          dictionaryId: 3,
          appliedSeq: 1_843_220_118,
          appliedTimeUs: (now - 840) * 1000,
          // A little movement, so the live charts have a line to draw.
          lagMs: Math.round(840 + 420 * Math.sin(now / 40_000)),
          workerQueueDepths: [0, 2, 0, Math.max(0, Math.round(14 + 10 * Math.sin(now / 25_000)))],
          nowMs: now,
          workerBusySinceMs: [null, now - 120, null, now - 95_000],
        };
      }),

    getScript: (id) =>
      read(() => {
        const script = visibleScripts().find((s) => s.id === id);
        if (!script) throw new AdminApiError("not-found", `No script for ${id}.`, { status: 404 });
        return { ...script };
      }),
  };
}

/** A list route's search, filters, sort and paging, as HappyView does them (happyview#612), for the fixtures. */
function pageList<T>(
  rows: T[],
  query: ListPageQuery,
  text: (row: T) => string[],
  filters: Record<string, (row: T, value: string) => boolean>,
  sorts: Record<string, (row: T) => string | undefined>,
  byDefault: string,
): ListPage<T> {
  const q = query.q?.trim().toLowerCase();
  let kept = rows.filter((row) => !q || text(row).some((v) => v.toLowerCase().includes(q)));
  for (const [key, value] of Object.entries(query.filters ?? {})) {
    if (!value) continue;
    const test = filters[key];
    if (!test) throw new AdminApiError("invalid", `Unknown filter ${key}.`, { status: 400 });
    kept = kept.filter((row) => test(row, value));
  }
  const sort = query.sort ?? (query.dir ? byDefault : undefined);
  if (sort) {
    const key = sorts[sort];
    if (!key) throw new AdminApiError("invalid", `Unknown sort ${sort}.`, { status: 400 });
    kept = [...kept].sort((a, b) => {
      const x = key(a), y = key(b);
      if (x === y) return 0;
      if (x === undefined) return 1;
      if (y === undefined) return -1;
      return (x < y ? -1 : 1) * (query.dir === "desc" ? -1 : 1);
    });
  }
  if (query.limit === undefined && !query.cursor) return { items: kept, cursor: null };
  const start = query.cursor ? Number(query.cursor) : 0;
  const end = start + (query.limit ?? 500);
  return { items: kept.slice(start, end), cursor: end < kept.length ? String(end) : null };
}

/** A did:web document as HappyView builds it: the signing key, and the instance as its AppView. */
function fixtureDidDocument(did: string | null, entries: { fragment: string; type: string }[]) {
  const host = did?.startsWith("did:web:") ? decodeURIComponent(did.slice("did:web:".length)) : "cartridge.happyview.dev";
  return {
    "@context": ["https://www.w3.org/ns/did/v1", "https://w3id.org/security/multikey/v1"],
    id: did,
    verificationMethod: [{ id: `${did}#atproto`, type: "Multikey", controller: did, publicKeyMultibase: "zDnaeFixtureFixtureFixtureFixtureFixtureFixture" }],
    service: entries.map((e) => ({ id: e.fragment.startsWith("#") ? e.fragment : `#${e.fragment}`, type: e.type, serviceEndpoint: `https://${host}` })),
  };
}

/** A fixture counter: one point per step from `from` to `to` (now), by kind, with the plan's 30 days kept. */
function fixtureSeries(
  query: SeriesQuery,
  mode: string,
  values: (index: number, hourOfDay: number, hoursAgo: number) => Record<string, number>,
): Series {
  const width = query.step === "1h" ? HOUR : DAY;
  const to = query.to ? Date.parse(query.to) : NOW;
  const from = Math.floor(Date.parse(query.from) / width) * width;
  const points: Series["points"] = [];
  if (mode !== "empty") {
    for (let t = from, i = 0; t < to; t += width, i++) {
      if (NOW - t > 30 * DAY) continue;
      const hours = width / HOUR;
      const by: Record<string, number> = {};
      for (let h = 0; h < hours; h++) {
        const at = t + h * HOUR;
        for (const [k, v] of Object.entries(values(i * hours + h, new Date(at).getUTCHours(), Math.round((NOW - at) / HOUR)))) by[k] = (by[k] ?? 0) + v;
      }
      points.push({ start: new Date(t).toISOString(), total: Object.values(by).reduce((n, v) => n + v, 0), by });
    }
  }
  return { step: query.step, from: new Date(from).toISOString(), to: new Date(to).toISOString(), points, retentionDays: 30 };
}
