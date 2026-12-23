import type { HappyViewSession } from "@happyview/oauth-client-browser";
import type { AdminApi } from "../../core/data/api";
import { createHappyViewAdapter, type AdminRequest } from "../../core/data/happyview";
import { hosted } from "../../core/shell/instance";
import { createStore } from "../../core/store";
import { ROOT } from "../root";
import { sessionSend } from "./auth";

export type Instance = {
  api: AdminApi;
  /** Whether the instance shows the space inspector; unknown until it answers. */
  spaceInspector?: boolean;
  viewerDid?: string;
};

/** The instance this dashboard administers, shared by every screen. */
export const instance = createStore<Instance | undefined>(undefined);

let connected: HappyViewSession | undefined;
let generation = 0;
let hostedApi: AdminApi | undefined;

// Core's Astro screens read the instance from the host's store.
instance.subscribe(() => {
  const current = instance.get();
  if (!current) {
    hostedApi = undefined;
    return hosted.set({ status: "loading", label: "Loading…" });
  }
  if (current.api === hostedApi) return;
  hostedApi = current.api;
  hosted.set({ status: "ready", instance: { key: String(++generation), api: current.api, basePath: ROOT, viewerDid: current.viewerDid } });
});

/** The adapter for `send`: this build ships with its own server, or pairs with a headless one at least as new, so every release-gated feature is there. */
export const adapterFor = (send: (request: AdminRequest) => Promise<Response>): AdminApi =>
  createHappyViewAdapter({ send, ruleEdits: true, rateLimitToggle: true, spaceConsent: true, rateLimitOff: true, identityModes: true });

/** Connects to the instance as `session`, once. */
export function connect(session: HappyViewSession): void {
  if (connected === session) return;
  connected = session;
  const api = adapterFor(sessionSend(session));
  instance.set({ api, viewerDid: session.did });
  api
    .getFeatures()
    .then((features) => {
      if (connected !== session) return;
      instance.set((current) => current && { ...current, spaceInspector: features.spaceInspector });
    })
    // Unknown, the nav shows every section; the screens report their own errors.
    .catch(() => {});
}

/** Shows the screens on fixtures, in development. */
export function preview(api: AdminApi): void {
  connected = undefined;
  instance.set({ api });
}

export function disconnect(): void {
  connected = undefined;
  instance.set(undefined);
}
