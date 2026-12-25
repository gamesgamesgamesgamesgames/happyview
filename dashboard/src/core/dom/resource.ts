import { icon } from "@happyview/design-system/behaviors";
import { AdminApiError, type AdminErrorKind } from "../data/api";
import { button, h, skeleton } from "./h";

export type Loaded<T> =
  | { status: "loading" }
  | { status: "error"; kind: AdminErrorKind; message: string; title?: string; failures: number }
  | {
      status: "ready";
      data: T;
      /** Why the last reload failed; the data shown is from before it. */
      stale?: string;
      failures: number;
    };

export type Resource<T> = { get(): Loaded<T>; reload(): void };

/** Kept answers, per instance (where its screens are mounted), for loads that keep theirs. */
const kept = new Map<string, Map<string, unknown>>();

export const keptFor = (basePath: string) => kept.get(basePath) ?? kept.set(basePath, new Map()).get(basePath)!;

/** Forget every kept answer: on sign-out, so nothing outlives the identity that loaded it. */
export function clearKept(): void {
  kept.clear();
}

/**
 * Loads something from the instance, with a reload; `changed` runs as its
 * state moves. A reload that fails keeps what's shown and says so, unless
 * the instance refused, which shows as such. With `keep`, the last answer
 * for that key shows at once on a return visit while a fresh one loads.
 */
export function resource<T>(load: () => Promise<T>, changed: () => void, signal: AbortSignal, keep?: { basePath: string; key: string }): Resource<T> {
  const store = keep && keptFor(keep.basePath);
  let state: Loaded<T> = store?.has(keep!.key) ? { status: "ready", data: store.get(keep!.key) as T, failures: 0 } : { status: "loading" };
  let call = 0;
  let failures = 0;
  const run = () => {
    const mine = ++call;
    const again = mine > 1 || Boolean(store?.has(keep!.key));
    load().then(
      (data) => {
        if (signal.aborted || mine !== call) return;
        store?.set(keep!.key, data);
        state = { status: "ready", data, failures };
        changed();
      },
      (cause: unknown) => {
        if (signal.aborted || mine !== call) return;
        failures += 1;
        const refused = cause instanceof AdminApiError && (cause.kind === "unauthorized" || cause.kind === "forbidden" || cause.kind === "not-found");
        if (refused) store?.delete(keep!.key);
        if (!refused && again && state.status === "ready") {
          state = { ...state, stale: cause instanceof Error ? cause.message : "Couldn't refresh.", failures };
        } else {
          state = {
            status: "error",
            kind: cause instanceof AdminApiError ? cause.kind : "server",
            title: cause instanceof AdminApiError ? cause.title : undefined,
            message: cause instanceof Error ? cause.message : "Something went wrong.",
            failures,
          };
        }
        changed();
      },
    );
  };
  run();
  return {
    get: () => state,
    reload: () => {
      run();
      if (state.status === "error") {
        state = { status: "loading" };
        changed();
      }
    },
  };
}

const ERROR_TITLES: Record<AdminErrorKind, string> = {
  forbidden: "The instance refused access",
  unauthorized: "You've been signed out",
  "not-found": "That doesn't exist here",
  invalid: "The instance refused that",
  network: "Couldn't reach the instance",
  unavailable: "This instance can't be managed from here yet",
  server: "Something went wrong",
};

/** Refusals: no retry, a lock, and the host may name them itself. */
const REFUSALS = new Set<AdminErrorKind>(["forbidden", "unauthorized", "unavailable"]);

/** A load's failure, as core's ErrorState says it: `what` failed to load, or the instance refused. */
export function failed(what: string, error: Extract<Loaded<unknown>, { status: "error" }>, retry?: () => void): HTMLDivElement {
  const { kind, message, title } = error;
  if (REFUSALS.has(kind)) {
    const body = title === undefined && kind === "unauthorized" ? `Sign in again to see ${what}.` : message;
    return h(
      "div",
      { class: "hv-state hv-state--refused", role: "alert" },
      icon("lock"),
      h("h2", { class: "hv-state-title" }, title ?? ERROR_TITLES[kind]),
      h("div", { class: "hv-state-body" }, h("p", null, body)),
    );
  }
  return h(
    "div",
    { class: "hv-state hv-state--error", role: "alert" },
    icon("alert"),
    h("h2", { class: "hv-state-title" }, title ?? (kind === "not-found" ? ERROR_TITLES["not-found"] : `Couldn't load ${what}`)),
    h("div", { class: "hv-state-body" }, h("p", null, message)),
    retry && kind !== "not-found" && h("div", { class: "hv-state-action" }, button({ onclick: retry }, "Try again")),
  );
}

/** A load's loading rows or failure, or null once it's ready. */
export function pending<T>(loaded: Loaded<T>, what: string, retry: () => void, rows = 6): HTMLDivElement | null {
  if (loaded.status === "loading") return skeleton(`Loading ${what}…`, rows);
  if (loaded.status === "error") return failed(what, loaded, retry);
  return null;
}

/** A load under way, as core's ResourceView says it: a spinner and its words. */
export const loadingState = (label: string) =>
  h("div", { class: "hv-state hv-state--loading", role: "status" }, h("span", { class: "hv-spinner", "aria-hidden": "true" }), h("p", null, label));

/** Core's ResourceView before its content: loading, failed, or nothing once ready. */
export function viewState<T>(loaded: Loaded<T>, what: string, retry: () => void): HTMLDivElement | null {
  if (loaded.status === "loading") return loadingState(`Loading ${what}…`);
  if (loaded.status === "error") return failed(what, loaded, retry);
  return null;
}

/** What a failed reload left showing says so, with a retry. */
export function staleNotice<T>(loaded: Loaded<T>, retry: () => void): HTMLParagraphElement | null {
  if (loaded.status !== "ready" || !loaded.stale) return null;
  return h("p", { class: "hv-stale", role: "status" }, `Couldn't refresh: ${loaded.stale} `, h("button", { type: "button", class: "hv-link-button", onclick: retry }, "Try again"));
}
