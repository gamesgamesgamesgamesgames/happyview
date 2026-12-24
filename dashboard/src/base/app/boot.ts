import { createStore } from "../../core/store";
import { loadConfig } from "../config";
import { reachInstance } from "../reach";
import { keepAcrossSwaps } from "../swaps";
import { routerHost } from "../router";
import { setHost } from "../../core/dom/host";
import { gateByViewer } from "../../core/shell/viewer";
import { configure, session } from "./auth";
import { connect, disconnect, preview } from "./instance";

/** Development only: `?fixture=<mode>` shows the screens on core's fixtures, signed out; `&fresh` is an instance nobody has set up; `&viewer=<did>` views as that team member. */
export const fixture = import.meta.env.DEV ? new URLSearchParams(window.location.search).get("fixture") : null;

/** Whether /dashboard.json has loaded, and what's wrong with it if it can't be used. */
export const setup = createStore<{ ready: boolean; problem?: string }>({ ready: fixture !== null });

let booted = false;

/** Loads the config, waits for the instance to answer, restores the session, and connects once signed in. Safe to call more than once. */
export function boot(): void {
  if (booted) return;
  booted = true;
  keepAcrossSwaps();
  setHost(routerHost());
  gateByViewer();
  if (import.meta.env.DEV && fixture !== null) {
    const query = new URLSearchParams(window.location.search);
    void import("../../core/data/fixtures").then(({ createFixtureAdapter, FIXTURE_MODES }) =>
      preview(createFixtureAdapter({ mode: FIXTURE_MODES.find((known) => known === fixture) ?? "normal", fresh: query.has("fresh"), viewer: query.get("viewer") ?? undefined }), query.get("viewer") ?? undefined),
    );
    return;
  }
  session.state.subscribe(() => {
    const state = session.state.get();
    if (state.status === "signed-in") connect(state.session);
    else if (state.status !== "restoring") disconnect();
  });
  void loadConfig().then((loaded) => {
    if (typeof loaded === "string") {
      setup.set({ ready: true, problem: loaded });
      return;
    }
    reachInstance(loaded.instanceUrl, () => {
      configure(loaded);
      session.start();
      setup.set({ ready: true });
    });
  });
}
