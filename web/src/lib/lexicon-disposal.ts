import type { LexiconDisposal } from "@/lib/api";

/** What each lexicon defaults to: kept, unless the operator may not keep
 * one, which needs `lexicons:create`. */
export function defaultDisposals(
  ids: string[],
  canKeep: boolean,
): Record<string, LexiconDisposal> {
  const choice: LexiconDisposal = canKeep ? "keep" : "remove";
  return Object.fromEntries(ids.map((id) => [id, choice]));
}
