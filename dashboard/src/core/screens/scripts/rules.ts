import type { AdminApi } from "../../data/api";
import { handlerLabel, REPO_EVENTS, scriptTarget, type ScriptTarget } from "../../data/handlers";
import { lexiconTitle } from "../../data/nsid";
import type { PluginHook } from "../../data/plugins";
import type { HandlerTrigger, LexiconSummary, LexiconType, ScriptPatch, ScriptSummary } from "../../data/types";
import type { FilterDef, SortField } from "@happyview/design-system/behaviors";

/** A menu choice, or a line between groups of them. */
export type ChoiceOption = { value: string; label: string } | { separator: true };

/** A repo event's name ("Account deleted"), which titles its row instead of its trigger. */
export function eventLabel(id: string): string | undefined {
  const target = scriptTarget(id);
  return target.kind === "event" ? target.label : undefined;
}

export function filterScripts(list: ScriptSummary[], query: string, descending = false): ScriptSummary[] {
  const q = query.trim().toLowerCase();
  const shown = list
    .filter(
      (s) =>
        !q ||
        s.id.toLowerCase().includes(q) ||
        eventLabel(s.id)?.toLowerCase().includes(q) ||
        s.description?.toLowerCase().includes(q) ||
        s.language.includes(q),
    )
    .sort((a, b) => a.nsid.localeCompare(b.nsid) || a.trigger.localeCompare(b.trigger));
  return descending ? shown.reverse() : shown;
}

/** What the script list sorts on. All client-side: the list loads every script at once. */
export const SCRIPT_SORTS: SortField<ScriptSummary>[] = [
  { id: "name", label: "Lexicon", get: (s) => `${s.nsid} ${s.trigger}` },
  { id: "trigger", label: "Trigger", get: (s) => `${s.trigger} ${s.nsid}` },
  { id: "updated", label: "Updated", get: (s) => (s.updatedAt ? Date.parse(s.updatedAt) : undefined) },
  { id: "runs", label: "Runs, last 24h", get: (s) => s.stats?.runs },
  { id: "failures", label: "Failures, last 24h", get: (s) => s.stats?.failures },
  { id: "runtime", label: "Average runtime", get: (s) => s.stats?.meanMs ?? undefined },
];

export function scriptFilters(list: ScriptSummary[]): FilterDef<ScriptSummary>[] {
  const distinct = (pick: (s: ScriptSummary) => string) => [...new Set(list.map(pick))].sort().map((v) => ({ value: v, label: v }));
  return [
    { kind: "choice", id: "trigger", label: "Trigger", options: distinct((s) => s.trigger), get: (s) => s.trigger },
    { kind: "choice", id: "language", label: "Language", options: distinct((s) => s.language), get: (s) => s.language },
    {
      kind: "choice",
      id: "source",
      label: "Source",
      options: [
        { value: "manual", label: "Saved on this instance" },
        { value: "project", label: "Project file" },
      ],
      get: (s) => s.source,
    },
    { kind: "dates", id: "updated", label: "Updated", get: (s) => s.updatedAt },
    { kind: "numbers", id: "runs", label: "Runs, last 24h", get: (s) => s.stats?.runs },
    { kind: "numbers", id: "failures", label: "Failures, last 24h", get: (s) => s.stats?.failures },
  ];
}

/** The triggers a script can handle, and the lexicon type each one needs. */
export const SCRIPT_TRIGGERS: { trigger: HandlerTrigger; type: LexiconType }[] = [
  { trigger: "record.index", type: "record" },
  { trigger: "record.create", type: "record" },
  { trigger: "record.update", type: "record" },
  { trigger: "record.delete", type: "record" },
  { trigger: "labeler.apply", type: "record" },
  { trigger: "xrpc.query", type: "query" },
  { trigger: "xrpc.procedure", type: "procedure" },
];

/** The Trigger menu: a lexicon's triggers, then repo events, then a job type or a plugin's hook. */
export const TRIGGER_OPTIONS: ChoiceOption[] = [
  ...SCRIPT_TRIGGERS.map((t) => ({ value: t.trigger, label: `${t.trigger} (${handlerLabel(t.trigger)})` })),
  { separator: true },
  ...REPO_EVENTS.map((e) => ({ value: e.trigger, label: `${e.trigger} (${e.label})` })),
  { separator: true },
  { value: "job.run", label: "job.run (Job)" },
  { value: "hook", label: "hook (Plugin hook)" },
];

export const DESCRIPTION_MAX = 300;

/** A declared hook, as its trigger suffix names it. */
export type HookChoice = { suffix: string; description: string | null };

export const hookChoices = (plugins: { id: string; hooks: PluginHook[] }[]): HookChoice[] =>
  plugins.flatMap((p) => p.hooks.map((h) => ({ suffix: `${p.id}/${h.name}`, description: h.description }))).sort((a, b) => a.suffix.localeCompare(b.suffix));

/** The lexicons a trigger can be attached to. */
export function lexiconsFor(trigger: string, lexicons: LexiconSummary[]): LexiconSummary[] {
  const type = SCRIPT_TRIGGERS.find((t) => t.trigger === trigger)?.type;
  return lexicons.filter((l) => l.type === type).sort((a, b) => a.nsid.localeCompare(b.nsid));
}

/** Why a script can't be saved yet, or null when it can. `missing` is what its trigger still needs. */
export function scriptProblem(input: { missing: string | null; body: string; description: string }): string | null {
  if (input.missing) return input.missing;
  if (!input.body.trim()) return "A script needs a body.";
  if (input.description.length > DESCRIPTION_MAX) return `Keep the description to ${DESCRIPTION_MAX} characters.`;
  return null;
}

type ScriptFields = { language: string; body: string; description: string };

/**
 * What an edit changed. The body goes only when it or the language changed,
 * so a script that still needs migration keeps taking description edits.
 */
export function scriptPatch(initial: ScriptFields, current: ScriptFields): ScriptPatch {
  const description = current.description.trim();
  return {
    ...(current.language !== initial.language ? { language: current.language } : {}),
    ...(current.body !== initial.body || current.language !== initial.language ? { body: current.body } : {}),
    ...(description !== initial.description.trim() ? { description: description || null } : {}),
  };
}

/**
 * Save an edit as a PATCH of what changed, or nothing when nothing did. A
 * release without `patchRequests` gets the whole script as a POST, the one
 * edit its CORS allows.
 */
export async function saveScriptEdit(api: AdminApi, id: string, initial: ScriptFields, current: ScriptFields): Promise<void> {
  if (!api.capabilities.patchRequests) {
    await api.saveScript({ id, language: current.language, body: current.body, description: current.description.trim() || undefined });
    return;
  }
  const patch = scriptPatch(initial, current);
  if (Object.keys(patch).length > 0) await api.updateScript(id, patch);
}

export function scriptTitle(id: string, target: ScriptTarget): string {
  switch (target.kind) {
    case "lexicon":
      return `${lexiconTitle(target.nsid)}: ${handlerLabel(target.trigger)}`;
    case "event":
      return target.label;
    case "job":
      return `Job: ${target.type}`;
    case "hook":
      return `Plugin hook: ${target.hook}`;
    case "other":
      return id;
  }
}

export function deleteEffect(target: ScriptTarget): string {
  switch (target.kind) {
    case "lexicon":
      return target.trigger.startsWith("xrpc.")
        ? "The endpoint stops answering until a script handles it again."
        : "Events stop running through it. Records keep indexing as they are.";
    case "job":
      return "Jobs of this type fail until a script handles them again.";
    case "hook":
      return "The plugin acts as if nobody implements the hook.";
    case "event":
    case "other":
      return "Events stop running through it.";
  }
}
