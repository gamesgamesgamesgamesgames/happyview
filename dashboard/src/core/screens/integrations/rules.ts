import type { PublishTarget } from "../../data/types";

const SEGMENT = /^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?$/;

/**
 * What's wrong with a rule's pattern, or null (HappyView's own rules, as its
 * dashboard checks them): `*`, a prefix ending `.*`, or an exact NSID.
 */
export function patternProblem(pattern: string): string | null {
  const p = pattern.trim();
  if (!p) return "Enter a pattern.";
  if (p === "*") return null;
  if (p === ".*" || p.startsWith(".*")) return "Add a name before .*";
  const prefix = p.endsWith(".*") ? p.slice(0, -2) : p;
  if (prefix.includes("*")) return "* works alone, or as a trailing .* after a prefix.";
  const segments = prefix.split(".");
  if (segments.some((s) => s === "")) return "A segment is empty.";
  const bad = segments.find((s) => !SEGMENT.test(s));
  if (bad) return `"${bad}" takes only letters, digits and inner hyphens.`;
  if (!p.endsWith(".*") && segments.length < 3) return "Not an NSID: an exact pattern has at least three segments, like com.example.thing.";
  return null;
}

/** Whether a pattern covers an NSID, as HappyView matches them: a prefix's authority in any case. */
export function covers(pattern: string, nsid: string): boolean {
  const p = pattern.trim();
  return p === "*" || p === nsid || (p.endsWith(".*") && nsid.toLowerCase().startsWith(p.slice(0, -1).toLowerCase()));
}

/** How specific a pattern is, as HappyView ranks them: `*`, then prefixes by length, then exact NSIDs. */
function specificity(pattern: string): [number, number] {
  const p = pattern.trim();
  if (p === "*") return [0, 0];
  return p.endsWith(".*") ? [1, p.slice(0, -2).split(".").length] : [2, p.split(".").length];
}

const moreSpecific = (a: string, b: string) => {
  const [x, y] = [specificity(a), specificity(b)];
  return x[0] > y[0] || (x[0] === y[0] && x[1] > y[1]);
};

/** The lexicons a new pattern matches, and how many of those a more specific rule already takes. */
export function coverageOf(pattern: string, others: string[], nsids: string[]): { matched: number; claimed: number } {
  const matched = nsids.filter((nsid) => covers(pattern, nsid));
  const claimed = matched.filter((nsid) => others.some((o) => covers(o, nsid) && moreSpecific(o, pattern)));
  return { matched: matched.length, claimed: claimed.length };
}

export function coverageText({ matched, claimed }: { matched: number; claimed: number }): string {
  if (matched === 0) return "Matches no lexicons.";
  const head = `Matches ${matched} ${matched === 1 ? "lexicon" : "lexicons"}.`;
  if (claimed === 0) return head;
  return `${head} ${claimed === 1 ? "1 of them follows" : `${claimed} of them follow`} a more specific rule.`;
}

/** Why a rule can't be changed here: the viewer lacks the permission, or HappyView can't take the PATCH. */
export const ruleLocked = ({ patchRequests }: { patchRequests: boolean }): string =>
  patchRequests ? "Changing a rule needs the lexicons:publish permission." : "Changing a rule needs a newer HappyView release.";

/** A target's name: its handle or DID, or what kind of account it is. */
export function targetName(t: Pick<PublishTarget, "kind" | "did" | "handle">): string {
  if (t.handle) return `@${t.handle}`;
  if (t.did) return t.did;
  return t.kind === "instance" ? "This instance's account" : "A linked repo";
}

/**
 * A target's radio key. Without linked-repos:read HappyView hides each repo's
 * id, so those are keyed by position and can't be chosen (`hidden`).
 */
export const targetKey = (t: Pick<PublishTarget, "kind" | "linkedRepoId">, index = 0) =>
  t.kind === "instance" ? "instance" : t.linkedRepoId ? `repo:${t.linkedRepoId}` : `hidden:${index}`;
