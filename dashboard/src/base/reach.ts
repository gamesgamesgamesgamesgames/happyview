import { safeUrl } from "../core/safeUrl";
import { createStore } from "../core/store";

/** What the instance's public /config says about how the dashboard looks. */
export type Branding = { appName: string | null; logoUrl: string | null };

/** Why the dashboard couldn't load the instance's public /config. */
export type Unreached =
  /** It answered 421: it doesn't serve this host name, and asking again gets the same answer. */
  | { kind: "unknown-host"; host: string; localhost: boolean }
  /** No answer, or an error answer: it may be starting or down. */
  | { kind: "unreachable"; detail: string };

export type Reach = { status: "reaching" } | { status: "unreached"; failure: Unreached; retrying: boolean } | { status: "reached" };

export const reach = createStore<Reach>({ status: "reaching" });
export const branding = createStore<Branding>({ appName: null, logoUrl: null });

const FIRST_RETRY_MS = 1_000;
const MAX_RETRY_MS = 30_000;

/** How long to wait before retry number `attempt`, counting from 0: doubling from a second, up to 30. */
export const retryDelay = (attempt: number): number => Math.min(FIRST_RETRY_MS * 2 ** Math.max(0, attempt), MAX_RETRY_MS);

export function unreached(status: number | null, instanceUrl: string, detail: string): Unreached {
  if (status !== 421) return { kind: "unreachable", detail };
  const url = new URL(instanceUrl);
  return { kind: "unknown-host", host: url.host, localhost: url.hostname === "localhost" };
}

/** The name and logo from /config. A logo has to be an https URL, or http on a loopback instance. */
export function brandingOf(raw: unknown, instanceUrl: string): Branding {
  const config = (raw && typeof raw === "object" ? raw : {}) as { app_name?: unknown; logo_url?: unknown };
  const appName = typeof config.app_name === "string" && config.app_name.trim() ? config.app_name.trim() : null;
  const logo = typeof config.logo_url === "string" && config.logo_url ? config.logo_url : null;
  let logoUrl: string | null = null;
  if (logo) {
    try {
      logoUrl = safeUrl(new URL(logo, instanceUrl).href, { allowLoopbackHttp: true });
    } catch {
      logoUrl = null;
    }
  }
  return { appName, logoUrl };
}

async function readConfig(instanceUrl: string): Promise<{ branding: Branding } | { failure: Unreached }> {
  let response: Response;
  try {
    response = await fetch(`${instanceUrl.replace(/\/$/, "")}/config`, { credentials: "omit", cache: "no-cache" });
  } catch (cause) {
    return { failure: unreached(null, instanceUrl, cause instanceof Error ? cause.message : String(cause)) };
  }
  if (!response.ok) return { failure: unreached(response.status, instanceUrl, `The server answered ${response.status}.`) };
  try {
    return { branding: brandingOf(await response.json(), instanceUrl) };
  } catch {
    return { failure: unreached(null, instanceUrl, "The server's answer wasn't JSON.") };
  }
}

let again: () => void = () => {};

/** Tries again at once, while the instance is unreachable. */
export function reachNow(): void {
  again();
}

/**
 * Reads the instance's public /config until it answers, then runs `reached`.
 * An unreachable instance is retried with backoff; a host it doesn't serve
 * isn't, since asking again gets the same answer.
 */
export function reachInstance(instanceUrl: string, reached: () => void): void {
  let attempt = 0;
  let runs = 0;
  let done = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const run = async () => {
    clearTimeout(timer);
    const mine = ++runs;
    const outcome = await readConfig(instanceUrl);
    if (done || mine !== runs) return;
    if ("branding" in outcome) {
      done = true;
      again = () => {};
      branding.set(outcome.branding);
      reach.set({ status: "reached" });
      return reached();
    }
    reach.set({ status: "unreached", failure: outcome.failure, retrying: false });
    if (outcome.failure.kind !== "unreachable") return;
    timer = setTimeout(run, retryDelay(attempt));
    attempt += 1;
  };
  again = () => {
    const now = reach.get();
    if (now.status !== "unreached" || now.retrying || now.failure.kind !== "unreachable") return;
    reach.set({ ...now, retrying: true });
    void run();
  };
  void run();
}
