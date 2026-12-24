import type { HappyViewBrowserClient, HappyViewSession } from "@happyview/oauth-client-browser";
import { navigate } from "../router";
import { createStore } from "../../core/store";
import { isSignInCallback } from "./callback";
import { takeReturn } from "./returnTo";

/**
 * The states every dashboard shares, plus `Gated`: what its provider decides
 * a session may see. `restoring` covers both a page load with a stored
 * session and the return leg of an OAuth redirect, since `client.init()`
 * handles both, so the UI must not flash the sign-in form while it runs.
 */
export type SessionState<Gated> =
  | { status: "restoring" }
  | { status: "signed-out"; reason?: "expired" }
  | { status: "failed"; detail: string }
  | Gated;

/** What a dashboard does with a session once it has one: HappyProto's membership and terms gate, say. */
export type AuthProvider<Gated> = {
  client(): HappyViewBrowserClient;
  gate(session: HappyViewSession, fresh: boolean, report: (state: SessionState<Gated>) => void): Promise<void>;
  /** Told whether a session was found on load. */
  restored?(signedIn: boolean): void;
  signOut?(session: HappyViewSession): Promise<void>;
};

/**
 * One sign-in per page load. The result lives in module memory, which soft
 * navigation keeps, so moving between pages doesn't run the gate again. A
 * fresh sign-in lands where it started, when that's a page within `root`.
 */
export function createSession<Gated>(provider: AuthProvider<Gated>, home: string, root = "") {
  const state = createStore<SessionState<Gated>>({ status: "restoring" });
  const gate = (session: HappyViewSession, fresh = false) => provider.gate(session, fresh, state.set);
  let started = false;

  async function restore(): Promise<void> {
    // Before init(), which clears the callback's query from the URL.
    const fresh = isSignInCallback(window.location.search);
    const entry: unknown = window.history.state;
    try {
      const result = await provider.client().init();
      // Clearing the callback's query empties the entry, and ClientRouter can't navigate from an entry without its index.
      if (window.history.state === null && entry !== null) window.history.replaceState(entry, "");
      provider.restored?.(Boolean(result));
      if (!result) {
        state.set({ status: "signed-out" });
        return;
      }
      // Land where the sign-in started, else the home page; not /callback, which has no screen and would be a dead Back.
      if (fresh) navigate(takeReturn(root, window.location.origin) ?? home, { replace: true, force: true });
      await gate(result.session, fresh);
    } catch (cause) {
      state.set({
        status: "failed",
        detail: cause instanceof Error ? cause.message : "Could not restore your session.",
      });
    }
  }

  return {
    state,
    gate,
    start(): void {
      if (started) return;
      started = true;
      void restore();
    },
    async signOut(session: HappyViewSession): Promise<void> {
      try {
        await provider.signOut?.(session);
        await provider.client().logout(session.did);
      } finally {
        state.set({ status: "signed-out" });
      }
    },
  };
}
