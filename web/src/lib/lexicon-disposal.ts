import type { LexiconDisposal } from "@/lib/api";

/** What each lexicon starts as: kept, when the operator may keep one, which
 * needs `lexicons:create`. Otherwise nothing is chosen, since removing
 * deletes the records too. */
export function defaultDisposals(
  ids: string[],
  canKeep: boolean,
): Partial<Record<string, LexiconDisposal>> {
  return canKeep ? Object.fromEntries(ids.map((id) => [id, "keep"])) : {};
}

/** Whether every lexicon has a choice. */
export function everyChosen(
  ids: string[],
  choices: Partial<Record<string, LexiconDisposal>>,
): choices is Record<string, LexiconDisposal> {
  return ids.every((id) => choices[id] !== undefined);
}
