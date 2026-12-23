/**
 * Which HappyView release a project runs, for features a release brings.
 *
 * Versions read like `3.0.0-alpha.41`: a semver core and an optional
 * prerelease of dot-separated parts, compared as semver does.
 */

/**
 * The first HappyView release whose CORS allows PATCH and PUT, so the
 * dashboard can change publishing rules from the browser
 * (gamesgamesgamesgamesgames/happyview#543, shipped in v3.0.0-beta.33).
 * Auto-publish, labeler pause and API client disable need it. Any alpha
 * sorts before it, as semver orders prereleases.
 */
export const RULE_EDITS_SINCE: string | null = "3.0.0-beta.33";

/**
 * The first HappyView release with the per-lexicon rate-limit switch
 * (`rate_limited`, gamesgamesgamesgamesgames/happyview#544, shipped in
 * v3.0.0-beta.34). The switch is editable on projects running it or newer.
 */
export const RATE_LIMIT_TOGGLE_SINCE: string | null = "3.0.0-beta.34";

type Parsed = { core: number[]; pre: string[] };

function parse(version: string): Parsed | null {
  const match = /^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?/.exec(version.trim());
  if (!match) return null;
  return { core: [Number(match[1]), Number(match[2]), Number(match[3])], pre: match[4] ? match[4].split(".") : [] };
}

/** Negative, zero or positive, as `a` is older than, the same as or newer than `b`. Null if either can't be read. */
export function compareVersions(a: string, b: string): number | null {
  const x = parse(a);
  const y = parse(b);
  if (!x || !y) return null;
  for (let i = 0; i < 3; i++) if (x.core[i] !== y.core[i]) return x.core[i]! - y.core[i]!;
  // A release is newer than any of its prereleases.
  if (x.pre.length === 0 || y.pre.length === 0) return y.pre.length - x.pre.length;
  for (let i = 0; i < Math.max(x.pre.length, y.pre.length); i++) {
    const p = x.pre[i];
    const q = y.pre[i];
    if (p === undefined) return -1;
    if (q === undefined) return 1;
    const pn = /^\d+$/.test(p) ? Number(p) : null;
    const qn = /^\d+$/.test(q) ? Number(q) : null;
    if (pn !== null && qn !== null) {
      if (pn !== qn) return pn - qn;
    } else if (pn !== null) return -1;
    else if (qn !== null) return 1;
    else if (p !== q) return p < q ? -1 : 1;
  }
  return 0;
}

/** Whether `version` is `since` or newer. False when either is unknown. */
export function atLeast(version: string | undefined, since: string | null): boolean {
  if (!version || !since) return false;
  const order = compareVersions(version, since);
  return order !== null && order >= 0;
}

/**
 * The first HappyView release whose API clients carry
 * `require_space_consent` (gamesgamesgamesgamesgames/happyview#547, released
 * in 3.0.0-beta.36): the consent switch and badges appear on projects running
 * it or newer.
 */
export const SPACE_CONSENT_SINCE: string | null = "3.0.0-beta.36";

/**
 * The first HappyView release where an API client's rate limit can be
 * turned off (`rate_limit_enabled`, gamesgamesgamesgamesgames/happyview#582,
 * HAP-460, merged for 3.0.0-beta.38). Older releases get the instance
 * default and a custom bucket only.
 */
export const RATE_LIMIT_OFF_SINCE: string | null = "3.0.0-beta.38";

/**
 * The first HappyView release that takes the identity-mode steps from a
 * management ticket (/admin/service-identity/setup…, spaces-fix, HAP-632's
 * follow-up), released in 3.0.0-beta.40: Change mode, the setup steps and
 * Sync to PLC appear on projects running it or newer, as the fleet reaches
 * it (Trezy, Dec 3: identity modes ship before the cut-over).
 */
export const IDENTITY_MODES_SINCE: string | null = "3.0.0-beta.40";

/** The version gates read: the project's record when it's a version, else what the instance reported about itself. */
export function runningVersion(recorded: string, reported: string | null): string {
  return compareVersions(recorded, recorded) !== null ? recorded : (reported ?? recorded);
}

/**
 * What a project's instance says it runs, asked once per project for the
 * page's life (MARVIN, Dec 3). A failed ask is null and isn't kept, so the
 * gates stay off (fail-closed) and the next visit asks again. Only a
 * parseable version is kept: anything else reads as unknown.
 */
const reported = new Map<string, Promise<string | null>>();
export function reportedVersion(id: string, ask: () => Promise<string | null>): Promise<string | null> {
  let found = reported.get(id);
  if (!found) {
    found = ask()
      .then((v) => (v && compareVersions(v, v) !== null ? v : null))
      .catch(() => {
        reported.delete(id);
        return null;
      });
    reported.set(id, found);
  }
  return found;
}
