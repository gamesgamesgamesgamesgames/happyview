import type { HandlerTrigger, LexiconType, RepoEventTrigger, ScriptTrigger } from "./types";

/**
 * Handler names, one set everywhere (review M4).
 *
 * A record lexicon has five handler slots: one per record event, plus a
 * fallback that runs for any event without its own handler. A query or
 * procedure has exactly one, and it's simply "Handler": calling it "Default"
 * would suggest a fallback where there is nothing to fall back from.
 */

type Slot = { trigger: HandlerTrigger; label: string };

const RECORD_SLOTS: Slot[] = [
  { trigger: "record.index", label: "Any event (fallback)" },
  { trigger: "record.create", label: "Create" },
  { trigger: "record.update", label: "Update" },
  { trigger: "record.delete", label: "Delete" },
  { trigger: "labeler.apply", label: "Label applied" },
];

export function handlerSlots(type: LexiconType): Slot[] {
  switch (type) {
    case "record":
      return RECORD_SLOTS;
    case "query":
      return [{ trigger: "xrpc.query", label: "Handler" }];
    case "procedure":
      return [{ trigger: "xrpc.procedure", label: "Handler" }];
    case "subscription":
    case "space":
    case "definitions":
      return [];
  }
}

export function handlerLabel(trigger: string): string {
  if (trigger === "xrpc.query" || trigger === "xrpc.procedure") return "Handler";
  return RECORD_SLOTS.find((slot) => slot.trigger === trigger)?.label ?? trigger;
}

/** `record.create:com.example.post` → { trigger: "record.create", nsid: "com.example.post" } */
export function splitScriptId(id: string): { trigger: string; nsid: string } {
  const index = id.indexOf(":");
  if (index === -1) return { trigger: id, nsid: "" };
  return { trigger: id.slice(0, index), nsid: id.slice(index + 1) };
}

export function scriptId(trigger: HandlerTrigger, nsid: string): string {
  return `${trigger}:${nsid}`;
}

export const REPO_EVENTS: { trigger: RepoEventTrigger; label: string }[] = [
  { trigger: "identity:update", label: "Identity updated" },
  { trigger: "account:update", label: "Any account event" },
  { trigger: "account:activate", label: "Account activated" },
  { trigger: "account:deactivate", label: "Account deactivated" },
  { trigger: "account:suspend", label: "Account suspended or taken down" },
  { trigger: "account:delete", label: "Account deleted" },
  { trigger: "repo:sync", label: "Repo resynced" },
];

const HANDLER_TRIGGERS: HandlerTrigger[] = ["record.index", "record.create", "record.update", "record.delete", "labeler.apply", "xrpc.query", "xrpc.procedure"];

export const isRepoEvent = (trigger: string): trigger is RepoEventTrigger => REPO_EVENTS.some((e) => e.trigger === trigger);

export const isHandlerTrigger = (trigger: string): trigger is HandlerTrigger => (HANDLER_TRIGGERS as string[]).includes(trigger);

export const isScriptTrigger = (trigger: string): trigger is ScriptTrigger =>
  isHandlerTrigger(trigger) || isRepoEvent(trigger) || trigger === "job.run" || trigger === "hook";

/** What a script id names: a lexicon's handler, a repo event, a job type, or a plugin's hook. */
export type ScriptTarget =
  | { kind: "lexicon"; trigger: HandlerTrigger; nsid: string }
  | { kind: "event"; trigger: RepoEventTrigger; label: string }
  | { kind: "job"; type: string }
  | { kind: "hook"; hook: string }
  /** Labels on accounts rather than records: `labeler.apply:_actor`. */
  | { kind: "actor" }
  | { kind: "other" };

/** The suffix a labeler.apply script takes for labels on accounts. */
export const ACTOR_SUFFIX = "_actor";

export function scriptTarget(id: string): ScriptTarget {
  const event = REPO_EVENTS.find((e) => e.trigger === id);
  if (event) return { kind: "event", trigger: event.trigger, label: event.label };
  const { trigger, nsid } = splitScriptId(id);
  if (!nsid) return { kind: "other" };
  if (trigger === "job.run") return { kind: "job", type: nsid };
  if (trigger === "hook") return { kind: "hook", hook: nsid };
  if (trigger === "labeler.apply" && nsid === ACTOR_SUFFIX) return { kind: "actor" };
  return isHandlerTrigger(trigger) ? { kind: "lexicon", trigger, nsid } : { kind: "other" };
}

/** The id a script on `trigger` gets: a repo event's trigger alone, any other's with its suffix. */
export function composeScriptId(trigger: ScriptTrigger, suffix: string): string {
  return isRepoEvent(trigger) ? trigger : `${trigger}:${suffix}`;
}

const JOB_TYPE = /^[a-z0-9][a-z0-9._-]*$/;

/** Why `value` can't name a new job type, by HappyView's trigger grammar, or null when it can. */
export function jobTypeProblem(value: string): string | null {
  if (value === "") return "Enter a job type.";
  if (value.length > 128) return "Keep it to 128 characters.";
  if (!JOB_TYPE.test(value)) return "Lowercase letters, numbers, dots, hyphens, and underscores only.";
  if (value.startsWith("happyview.")) return "The happyview. prefix is for built-in jobs.";
  if (value.endsWith(".test")) return "A final .test is for test files.";
  return null;
}

/** What a new script on `trigger` still needs before it has an id, or null when it has one. */
export function suffixProblem(trigger: ScriptTrigger, suffix: string): string | null {
  if (isRepoEvent(trigger)) return null;
  if (trigger === "job.run") return jobTypeProblem(suffix);
  if (trigger === "hook") return suffix ? null : "Pick a plugin hook.";
  return suffix ? null : "Pick a lexicon.";
}
