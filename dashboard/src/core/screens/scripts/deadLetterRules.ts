import type { BulkOutcome, DeadLetter } from "../../data/types";
import { eventLabel } from "./rules";

/** Dispatched on document when dead letters are retried, re-indexed, or dismissed, so a count of them can be read again. */
export const DEAD_LETTERS_CHANGED = "hv-dead-letters-changed";

export type DeadLetterKind = "record" | "label" | "event";
export type DeadLetterAction = "retry" | "reindex" | "dismiss";

export function letterKind(letter: Pick<DeadLetter, "action">): DeadLetterKind {
  if (letter.action === "label") return "label";
  return eventLabel(letter.action) ? "event" : "record";
}

/** HappyView can't retry a label's: the labeler's event is gone. */
export const canRetry = (letter: Pick<DeadLetter, "action">) => letterKind(letter) !== "label";

/** Only a record's can be fetched again from its data server. */
export const canReindex = (letter: Pick<DeadLetter, "action">) => letterKind(letter) === "record";

/** What failed, for a row's title: the collection, the labeler's script, or the event. */
export function letterTitle(letter: Pick<DeadLetter, "action" | "collection" | "lexicon">): string {
  const kind = letterKind(letter);
  if (kind === "event") return eventLabel(letter.action)!;
  return letter.collection ?? letter.lexicon ?? letter.action;
}

/** The script that failed: a label's and an event's are named by the dead letter; a record's resolves by action, so its lexicon's Scripts tab. */
export function failedScript(letter: Pick<DeadLetter, "action" | "lexicon">): { script: string } | { lexicon: string } | null {
  const kind = letterKind(letter);
  if (kind === "event") return { script: letter.action };
  if (kind === "label") return letter.lexicon ? { script: letter.lexicon } : null;
  return letter.lexicon ? { lexicon: letter.lexicon } : null;
}

/** The record an at:// URI names, when it has all three parts. */
export function recordOf(uri: string | null): { did: string; collection: string; rkey: string } | null {
  const match = uri && /^at:\/\/([^/]+)\/([^/]+)\/([^/]+)$/.exec(uri);
  return match ? { did: match[1]!, collection: match[2]!, rkey: match[3]! } : null;
}

/** The ids of `letters` that `action` applies to. */
export function eligible(letters: Pick<DeadLetter, "id" | "action" | "resolvedAt">[], action: DeadLetterAction): string[] {
  const applies = action === "retry" ? canRetry : action === "reindex" ? canReindex : () => true;
  return letters.filter((l) => !l.resolvedAt && applies(l)).map((l) => l.id);
}

const VERBS: Record<DeadLetterAction, string> = { retry: "retried", reindex: "re-indexed", dismiss: "dismissed" };

/** A bulk action's toast, and whether anything failed. */
export function bulkMessage(action: DeadLetterAction, outcome: BulkOutcome, collection?: string): { text: string; failed: boolean } {
  const verb = VERBS[action];
  if (outcome.succeeded === null) return { text: `Dismissed every unresolved failure${collection ? ` in ${collection}` : ""}.`, failed: false };
  const done = `${outcome.succeeded} ${outcome.succeeded === 1 ? "failure" : "failures"} ${verb}`;
  if (outcome.failed === 0) return { text: `${done}.`, failed: false };
  return { text: `${done}, ${outcome.failed} failed${outcome.firstError ? `: ${outcome.firstError}` : "."}`, failed: true };
}
