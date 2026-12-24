const KEY = "hv-sign-in-return";
const KEPT_MS = 15 * 60_000;

/**
 * `path` as somewhere to land after signing in, or null: only a path on this
 * origin, within the dashboard's `root`, and not the root itself or the
 * callback. Anything else lands on the home page.
 */
export function safeReturn(path: string, root: string, origin: string): string | null {
  if (!path.startsWith("/") || path.startsWith("//") || path.includes("\\")) return null;
  let url: URL;
  try {
    url = new URL(path, origin);
  } catch {
    return null;
  }
  if (url.origin !== origin) return null;
  const rest = root && url.pathname.startsWith(root) ? url.pathname.slice(root.length) : root ? null : url.pathname;
  if (rest === null || (rest !== "" && !rest.startsWith("/"))) return null;
  if (rest === "" || rest === "/" || rest === "/callback") return null;
  return `${url.pathname}${url.search}${url.hash}`;
}

/** Keeps where the sign-in started, for its return. */
export function keepReturn(path: string, now = Date.now()): void {
  try {
    sessionStorage.setItem(KEY, JSON.stringify({ path, at: now }));
  } catch {
    // Storage refused: the return lands on the home page.
  }
}

/** Where a sign-in that just came back should land, once, if it's safe and recent. */
export function takeReturn(root: string, origin: string, now = Date.now()): string | null {
  let kept: { path?: unknown; at?: unknown } | null;
  try {
    kept = JSON.parse(sessionStorage.getItem(KEY) ?? "null") as { path?: unknown; at?: unknown } | null;
    sessionStorage.removeItem(KEY);
  } catch {
    return null;
  }
  if (!kept || typeof kept.path !== "string" || typeof kept.at !== "number" || now - kept.at > KEPT_MS) return null;
  return safeReturn(kept.path, root, origin);
}
