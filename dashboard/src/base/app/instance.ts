import type { HappyViewSession } from "@happyview/oauth-client-browser";
import { FEATURES_CHANGED, type AdminApi } from "../../core/data/api";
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

/** A flag turned on or off: what the sidebar hides follows it. */
export function followFeatures(): void {
  const current = instance.get();
  if (!current) return;
  void current.api.getFeatures({ fresh: true }).then((features) => {
    const now = instance.get();
    if (now?.api !== current.api) return;
    instance.set({ ...now, spaceInspector: features.spaceInspector });
  });
}
if (typeof window !== "undefined" && "addEventListener" in window) window.addEventListener(FEATURES_CHANGED, followFeatures);

type ConfigCache = { read: Promise<unknown> | null };

/**
 * The adapter for `send`. This build ships with its own server, or pairs with
 * a headless one at least as new, so every release-gated feature is there.
 * A server a hosting platform manages keeps its domains to the platform.
 */
export const adapterFor = (send: (request: AdminRequest) => Promise<Response>, { configCache, platformManaged }: { configCache?: ConfigCache; platformManaged?: boolean } = {}): AdminApi =>
  createHappyViewAdapter({ send, configCache, platformManaged, ruleEdits: true, rateLimitToggle: true, spaceConsent: true, rateLimitOff: true, identityModes: true });

/** Connects to the instance as `session`, once its public config says what it offers. */
export function connect(session: HappyViewSession): void {
  if (connected === session) return;
  connected = session;
  const send = sessionSend(session);
  const configCache: ConfigCache = { read: null };
  // Unknown features read as absent: the nav shows every section, and the screens report their own errors.
  void adapterFor(send, { configCache })
    .getFeatures()
    .then((features) => {
      if (connected !== session) return;
      instance.set({ api: adapterFor(send, { configCache, platformManaged: features.platformManaged }), viewerDid: session.did, spaceInspector: features.spaceInspector });
    });
}

/** Shows the screens on fixtures, in development. */
export function preview(api: AdminApi, viewerDid?: string): void {
  connected = undefined;
  instance.set({ api, viewerDid });
}

export function disconnect(): void {
  connected = undefined;
  instance.set(undefined);
}
