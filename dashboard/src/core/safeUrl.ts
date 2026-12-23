const LOOPBACK = new Set(["localhost", "127.0.0.1", "[::1]"]);

/**
 * A server-supplied URL that's safe to open or link to, or null. Only https
 * passes, plus http to a loopback host when `allowLoopbackHttp` (an instance
 * run locally in development). Anything else (javascript:, data:, a relative
 * path) would run with, or land on, the dashboard's own origin.
 */
export function safeUrl(url: string, { allowLoopbackHttp = false }: { allowLoopbackHttp?: boolean } = {}): string | null {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  if (parsed.protocol === "https:") return parsed.href;
  if (parsed.protocol === "http:" && allowLoopbackHttp && LOOPBACK.has(parsed.hostname)) return parsed.href;
  return null;
}

/** Development builds accept a loopback http instance; production never does. */
export const devLoopback = (): boolean => Boolean((import.meta as { env?: { DEV?: boolean } }).env?.DEV);

/** An address as people read it: no scheme, no trailing slash. */
export const displayUrl = (url: string): string => url.replace(/^https?:\/\//, "").replace(/\/$/, "");
