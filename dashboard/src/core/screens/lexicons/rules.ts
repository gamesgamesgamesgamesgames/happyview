import { AdminApiError, type LexiconQuery } from "../../data/api";
import { handlerSlots } from "../../data/handlers";
import { isLocked, type LexiconDetail, type LexiconSettingsPatch, type Publication, type LexiconSummary, type LexiconType, type RecordQuery, type ValidationIssue } from "../../data/types";
import { lineForPath, parseJson, validateLexicon } from "../../data/validate";
import type { LexiconTab } from "../../routes";
import type { FilterDef, ListState, SortField } from "@happyview/design-system/behaviors";

const TYPE_LABELS: Record<LexiconType, string> = {
  record: "Record",
  query: "Query",
  procedure: "Procedure",
  subscription: "Subscription",
  space: "Space",
  definitions: "Definitions",
};

export const typeLabel = (type: LexiconType): string => TYPE_LABELS[type];

export const LEXICON_TAB_LABELS: Record<LexiconTab, string> = {
  details: "Details",
  json: "JSON",
  scripts: "Scripts",
  records: "Records",
  publishing: "Publishing",
  settings: "Settings",
};

/**
 * The tabs a lexicon has: Records only for records, Scripts only where there
 * are handlers, Publishing only for what this instance can publish, and
 * Settings only where there is something to set.
 */
export function lexiconTabs(lexicon: Pick<LexiconDetail, "type" | "source">): LexiconTab[] {
  const tabs: LexiconTab[] = ["details", "json"];
  if (handlerSlots(lexicon.type).length > 0) tabs.push("scripts");
  if (lexicon.type === "record") tabs.push("records");
  if (lexicon.source !== "network" && lexicon.source !== "plugin") tabs.push("publishing");
  if (lexicon.type === "record" || lexicon.type === "query" || lexicon.type === "procedure") tabs.push("settings");
  return tabs;
}

export type LexiconFilter = { query: string; type: LexiconType | "all"; descending?: boolean };

/** The search box over NSID and description. */
export function filterLexicons(list: LexiconSummary[], filter: LexiconFilter): LexiconSummary[] {
  const query = filter.query.trim().toLowerCase();
  const shown = list
    .filter((l) => filter.type === "all" || l.type === filter.type)
    .filter((l) => !query || l.nsid.toLowerCase().includes(query) || l.description?.toLowerCase().includes(query))
    .sort((a, b) => a.nsid.localeCompare(b.nsid));
  return filter.descending ? shown.reverse() : shown;
}

/** What the lexicon list sorts on. All client-side: the list loads every lexicon at once. */
export const LEXICON_SORTS: SortField<LexiconSummary>[] = [
  { id: "name", label: "Name", get: (l) => l.nsid },
  { id: "created", label: "Created", get: (l) => (l.createdAt ? Date.parse(l.createdAt) : undefined) },
  { id: "updated", label: "Updated", get: (l) => (l.updatedAt ? Date.parse(l.updatedAt) : undefined) },
  { id: "records", label: "Record count", get: (l) => l.recordCount },
  { id: "handlers", label: "Scripts", get: (l) => l.handlers.set },
];

export function lexiconFilters(types: LexiconType[]): FilterDef<LexiconSummary>[] {
  return [
    { kind: "choice", id: "type", label: "Type", options: types.map((t) => ({ value: t, label: typeLabel(t) })), get: (l) => l.type },
    {
      kind: "choice",
      id: "source",
      label: "Source",
      // A lexicon added here, pasted, written or synced from a project, is one kind; the network's and a plugin's differ.
      options: [
        { value: "here", label: "Added here" },
        { value: "network", label: "Network" },
        { value: "plugin", label: "Plugin" },
      ],
      get: (l) => (l.source === "network" || l.source === "plugin" ? l.source : "here"),
    },
    {
      kind: "choice",
      id: "scripts",
      label: "Scripts",
      options: [
        { value: "some", label: "Has scripts" },
        { value: "none", label: "No scripts" },
      ],
      get: (l) => (l.handlers.total === 0 ? undefined : l.handlers.set > 0 ? "some" : "none"),
    },
    { kind: "dates", id: "created", label: "Created", get: (l) => l.createdAt },
    { kind: "dates", id: "updated", label: "Updated", get: (l) => l.updatedAt },
    { kind: "numbers", id: "records", label: "Records", get: (l) => l.recordCount },
  ];
}

/**
 * HAP-623: the first page decides. An instance with more lexicons than one
 * page is searched, filtered and sorted by the instance, a page at a time;
 * otherwise all of them are here and the list does it itself, at once.
 */
export const LEXICON_PAGE = 500;

/** The types and sorts the instance takes (any other is a 400). */
export const SERVER_TYPES: LexiconType[] = ["record", "query", "procedure", "space", "definitions"];
export const SERVER_SORTS: Record<string, NonNullable<LexiconQuery["sort"]>> = { name: "id", created: "created_at", updated: "updated_at", records: "record_count" };

/** What the list's search, sort and filters ask the instance for. "Added here" is two layers, so it's filtered here. */
export function lexiconQuery(query: string, list: ListState): LexiconQuery {
  const type = list.filters.type?.choice as LexiconType | undefined;
  return {
    q: query.trim() || undefined,
    type: type && (SERVER_TYPES as string[]).includes(type) ? (type as LexiconQuery["type"]) : undefined,
    layer: list.filters.source?.choice === "network" || list.filters.source?.choice === "plugin" ? list.filters.source.choice : undefined,
    sort: SERVER_SORTS[list.sort] ?? "id",
    dir: list.descending ? "desc" : "asc",
  };
}

export type IssueAt = ValidationIssue & { line: number };

/** Where every problem in `text` is, by line: syntax first, then the lexicon's own rules. */
export function lintText(text: string, expectedId?: string): IssueAt[] {
  const parsed = parseJson(text);
  if (!parsed.ok) return [{ path: "", message: parsed.message, severity: "error", line: parsed.line }];
  return validateLexicon(parsed.value, expectedId).map((issue) => ({ ...issue, line: lineForPath(text, issue.path) }));
}

/**
 * Only lexicons uploaded to this instance are editable here. Network
 * lexicons are followed, and project lexicons belong to the project's
 * files, so both are read-only with the reason shown.
 */
export function readOnlyReason(lexicon: Pick<LexiconDetail, "source" | "path" | "locked" | "plugin">): string | undefined {
  if (lexicon.source === "network") return "From the network. It updates when its authority publishes a new version.";
  if (lexicon.source === "plugin") return `Installed with the ${lexicon.plugin?.id ?? "plugin"} plugin. It changes when the plugin ships a new version.`;
  // `locked: true` is a file on the instance's own disk (HAP-548); before HAP-548 every project lexicon is locked.
  if (lexicon.locked === true) return `Defined in ${lexicon.path ?? "the project"} on the instance's own disk. Change it there.`;
  if (isLocked(lexicon)) return `Defined in ${lexicon.path ?? "the project"}. Change it there and deploy.`;
  return undefined;
}

/** Whether two JSON texts are the same document, whatever their key order or spacing. */
export function sameJson(a: string, b: string): boolean {
  if (a === b) return true;
  try {
    return canonical(JSON.parse(a)) === canonical(JSON.parse(b));
  } catch {
    return false;
  }
}
const canonical = (value: unknown): string =>
  Array.isArray(value)
    ? `[${value.map(canonical).join(",")}]`
    : value && typeof value === "object"
      ? `{${Object.keys(value as object)
          .sort()
          .map((k) => `${JSON.stringify(k)}:${canonical((value as Record<string, unknown>)[k])}`)
          .join(",")}}`
      : JSON.stringify(value);

/**
 * The draft once the lexicon is read again: the text that was just saved
 * gives way to the instance's (its keys may be reordered); an edit made
 * since stays; an untouched draft that now matches is let go.
 */
export function afterReload(text: string | null, justSaved: string | null, saved: string): string | null {
  if (text === null) return null;
  if (justSaved !== null) return text === justSaved ? null : text;
  return sameJson(text, saved) ? null : text;
}

export type SettingsDraft = { indexed?: boolean; tokenCost: string; autoPublish: boolean | null; rateLimited?: boolean };

export const toSettingsDraft = (lexicon: LexiconDetail): SettingsDraft => ({
  indexed: lexicon.settings.indexed,
  tokenCost: lexicon.settings.tokenCost == null ? "" : String(lexicon.settings.tokenCost),
  autoPublish: lexicon.settings.autoPublish,
  rateLimited: lexicon.settings.rateLimited,
});

export function sameSettings(a: SettingsDraft, b: SettingsDraft): boolean {
  return a.indexed === b.indexed && a.tokenCost.trim() === b.tokenCost.trim() && a.autoPublish === b.autoPublish && a.rateLimited === b.rateLimited;
}

/** The most a call can cost: HappyView keeps it as a signed 32-bit number. */
const MAX_TOKEN_COST = 2_147_483_647;

/** Read the token cost field: empty means the instance default. */
export function parseTokenCost(value: string): { ok: true; value: number | null } | { ok: false; error: string } {
  const trimmed = value.trim();
  if (trimmed === "") return { ok: true, value: null };
  if (!/^\d+$/.test(trimmed)) return { ok: false, error: "Use a whole number, 0 or more." };
  const n = Number(trimmed);
  if (n > MAX_TOKEN_COST) return { ok: false, error: "Use a number up to 2,147,483,647." };
  return { ok: true, value: n };
}

/** What changed between the saved settings and the draft, as a patch. */
export function settingsPatch(lexicon: LexiconDetail, draft: SettingsDraft): LexiconSettingsPatch | { error: string } {
  const patch: LexiconSettingsPatch = {};
  if (draft.indexed !== undefined && draft.indexed !== lexicon.settings.indexed) patch.indexed = draft.indexed;
  if (lexicon.settings.tokenCost !== undefined) {
    const cost = parseTokenCost(draft.tokenCost);
    if (!cost.ok) return { error: cost.error };
    if (cost.value !== lexicon.settings.tokenCost) patch.tokenCost = cost.value;
  }
  if (draft.autoPublish !== null && draft.autoPublish !== lexicon.settings.autoPublish) patch.autoPublish = draft.autoPublish;
  if (draft.rateLimited !== undefined && draft.rateLimited !== lexicon.settings.rateLimited) patch.rateLimited = draft.rateLimited;
  return patch;
}

/** Why a lexicon's settings can't be changed here. */
export function fixedReason(lexicon: Pick<LexiconDetail, "source" | "path" | "locked">): string {
  if (lexicon.source === "network") return "Followed from the network: its indexing changes here, its token cost and rate limiting don't.";
  return lexicon.locked === true
    ? `Defined in ${lexicon.path ?? "the project"} on the instance's own disk. Change its indexing and token cost there.`
    : `Defined in ${lexicon.path ?? "the project"}. Change its indexing and token cost there and deploy.`;
}

type PublicationState = Pick<Publication, "status" | "lastError" | "publishedTo" | "destination" | "autoPublish">;

/** Publish when nothing is published or it's out of date, and again after a failed attempt. */
export const canPublishNow = (publication: PublicationState) =>
  ["unpublished", "withdrawn", "outdated", "moved"].includes(publication.status) || (publication.status === "current" && publication.lastError !== undefined);

/** Whether publishing is offered at all: with no rule, there's nowhere to publish to. */
export const offersPublish = (publication: PublicationState) => publication.status !== "no_rule";

export const publishLabel = (publication: PublicationState) => (publication.status === "unpublished" || publication.status === "withdrawn" ? "Publish now" : "Republish");

/** What unpublishing does, for its dialog. */
export function unpublishEffect(publication: PublicationState): string {
  const where = publication.publishedTo ?? publication.destination?.handle ?? publication.destination?.did;
  return [
    `This deletes its schema record${where ? ` from ${where}` : ""}, so other apps can't resolve this lexicon any more.`,
    publication.autoPublish && "Automatic publishing skips it until it's published by hand.",
  ]
    .filter(Boolean)
    .join(" ");
}

/** What deleting or removing a lexicon does, for its dialog. */
export function deleteLexiconEffect(lexicon: Pick<LexiconDetail, "source" | "type">): string {
  const effect =
    lexicon.source === "network"
      ? lexicon.type === "record"
        ? "HappyView stops syncing its schema from the network and stops indexing its records. Records already indexed stay unless you delete them too."
        : "HappyView stops syncing its schema from the network, and its endpoint stops answering."
      : lexicon.type === "record"
        ? "The instance stops indexing this collection. Records already indexed stay unless you delete them too."
        : "Its endpoint stops answering.";
  return `${effect} Its handlers stay, unused.`;
}

export const RECORD_PAGE = 25;

export type RecordDraft = { account: string; from: string; to: string; field: string; value: string };
export const NO_RECORD_FILTERS: RecordDraft = { account: "", from: "", to: "", field: "", value: "" };

/**
 * The query the filter form asks for, or what's wrong with it. Days are local:
 * From is from its first moment, To through its last (the instance's
 * `before` is exclusive, so the next day's start). A handle is resolved by
 * the caller.
 */
export function recordQuery(draft: RecordDraft, dir?: "asc" | "desc"): RecordQuery | string {
  const next: RecordQuery = dir ? { dir } : {};
  const account = draft.account.trim();
  if (account.startsWith("did:")) next.did = account;
  if (draft.from) next.after = new Date(`${draft.from}T00:00:00`).toISOString();
  if (draft.to) {
    const end = new Date(`${draft.to}T00:00:00`);
    end.setDate(end.getDate() + 1);
    next.before = end.toISOString();
  }
  if (next.after && next.before && next.after >= next.before) return "From has to be on or before To.";
  const field = draft.field.trim();
  if (field && !draft.value.trim()) return "Give the value the key should equal.";
  if (!field && draft.value.trim()) return "Give the key the value is for.";
  if (field) {
    next.field = field;
    next.value = draft.value.trim();
  }
  return next;
}

/** How long typing pauses before a network NSID is looked up. */
export const RESOLVE_DELAY_MS = 400;

/** Why a network lookup failed, in words for the field. */
export function lookupError(nsid: string, cause: unknown): string {
  if (cause instanceof AdminApiError && cause.kind === "not-found") {
    return `No lexicon found for ${nsid}. Check the NSID, or whether its authority publishes it.`;
  }
  return cause instanceof Error ? cause.message : `Couldn't look up ${nsid}.`;
}

/** A new lexicon's starting document. */
export const LEXICON_TEMPLATE = `{
  "lexicon": 1,
  "id": "com.example.thing",
  "defs": {
    "main": {
      "type": "record",
      "key": "tid",
      "record": {
        "type": "object",
        "required": ["createdAt"],
        "properties": {
          "createdAt": { "type": "string", "format": "datetime" }
        }
      }
    }
  }
}`;
