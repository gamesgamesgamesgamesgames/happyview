/**
 * Reading an NSID.
 *
 * DECISION: lexicons have no title field, so the title is derived from the
 * NSID's name segment, in title case as Figma draws it: `games.example.getGame`
 * reads "Get Game". Open
 * question for Trezy: keep deriving it, or add a title field.
 */

/** The NSID's last segment, its name. */
export function nsidName(nsid: string): string {
  const parts = nsid.split(".");
  return parts[parts.length - 1] ?? nsid;
}

/** The authority as a domain: every segment but the name, reversed. */
export function nsidAuthority(nsid: string): string {
  return nsid.split(".").slice(0, -1).reverse().join(".");
}

/** "getGame" → "Get Game", "ageRating" → "Age Rating", "game" → "Game". */
export function lexiconTitle(nsid: string): string {
  const words = nsidName(nsid)
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2")
    .split(/\s+/)
    .filter(Boolean);
  if (words.length === 0) return nsid;
  return words
    .map((word) => {
      // An acronym stays as written: "getDID" → "Get DID".
      if (word.length > 1 && word === word.toUpperCase()) return word;
      const lower = word.toLowerCase();
      return lower.charAt(0).toUpperCase() + lower.slice(1);
    })
    .join(" ");
}

/** `at://did/collection/rkey` → its parts, or null when it isn't one. */
export function parseAtUri(uri: string): { did: string; collection: string; rkey: string } | null {
  const match = /^at:\/\/([^/]+)\/([^/]+)\/([^/]+)$/.exec(uri);
  if (!match) return null;
  return { did: match[1]!, collection: match[2]!, rkey: match[3]! };
}
