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

/** Whether a pattern covers an NSID, as HappyView matches them. */
export function covers(pattern: string, nsid: string): boolean {
  const p = pattern.trim();
  return p === "*" || p === nsid || (p.endsWith(".*") && nsid.startsWith(p.slice(0, -1)));
}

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
