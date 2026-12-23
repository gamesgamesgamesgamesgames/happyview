import type { AdminApi } from "../data/api";
import { callerViewer, resolveViewer, type Viewer } from "../screens/team/viewer";
import { createStore, type Store } from "../store";
import { hosted, type CoreInstance } from "./instance";

const viewers = new WeakMap<AdminApi, Store<Viewer>>();

/**
 * The signed-in account's permissions on the instance, once per adapter: its
 * own (GET /admin/me), or, from a release without that, its row on the team.
 */
export function viewerOf({ api, viewerDid }: Pick<CoreInstance, "api" | "viewerDid">): Store<Viewer> {
  let found = viewers.get(api);
  if (!found) {
    const store = createStore(resolveViewer({ status: "loading" }, viewerDid));
    const fromTeam = () =>
      api.listTeam().then(
        (data) => store.set(resolveViewer({ status: "ready", data }, viewerDid)),
        () => store.set(resolveViewer({ status: "error" }, viewerDid)),
      );
    api.getCaller().then(
      (caller) => (caller ? store.set(callerViewer(caller)) : fromTeam()),
      () => fromTeam(),
    );
    viewers.set(api, (found = store));
  }
  return found;
}

const PERMISSION = /^[a-z-]+:[a-z-]+$/;

/**
 * The style that hides what the viewer can't use: an element marked
 * `data-needs="<permission> …"` shows only once the viewer is known to hold
 * one of them.
 */
export function needsRule(viewer: Viewer): string {
  if (viewer.ready && (viewer.all || viewer.unknown)) return "";
  const held = viewer.ready ? (viewer.permissions ?? []).filter((p) => PERMISSION.test(p)) : [];
  return `[data-needs]${held.map((p) => `:not([data-needs~="${p}"])`).join("")} { display: none !important; }`;
}

/** Keeps the page's `data-needs` rule in step with the viewer of the instance the host has. */
export function gateByViewer(doc: Document = document): () => void {
  if (!("adoptedStyleSheets" in doc)) return () => {};
  const sheet = new CSSStyleSheet();
  doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
  let watching: { api: AdminApi; stop: () => void } | undefined;
  const follow = () => {
    const state = hosted.get();
    const current = state.status === "ready" ? state.instance : null;
    if (current?.api === watching?.api) return;
    watching?.stop();
    watching = undefined;
    if (!current) return sheet.replaceSync("");
    const viewer = viewerOf(current);
    const apply = () => sheet.replaceSync(needsRule(viewer.get()));
    watching = { api: current.api, stop: viewer.subscribe(apply) };
    apply();
  };
  const stop = hosted.subscribe(follow);
  follow();
  return () => {
    stop();
    watching?.stop();
    doc.adoptedStyleSheets = doc.adoptedStyleSheets.filter((s) => s !== sheet);
  };
}

/** The viewer of a screen's instance: known by the time `onInstance` sets the screen up. */
export const viewing = (instance: Pick<CoreInstance, "api" | "viewerDid">): Viewer => viewerOf(instance).get();
