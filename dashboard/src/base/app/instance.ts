import type { HappyViewSession } from "@happyview/oauth-client-browser";
import type { AdminApi } from "../../core/data/api";
import { createHappyViewAdapter } from "../../core/data/happyview";
import { hosted } from "../../core/shell/instance";
import { createStore } from "../../core/store";
import { atLeast, IDENTITY_MODES_SINCE, RATE_LIMIT_OFF_SINCE, RATE_LIMIT_TOGGLE_SINCE, RULE_EDITS_SINCE, SPACE_CONSENT_SINCE } from "../version";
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

/** Connects to the instance as `session`, once, then gates its features by the version it runs. */
export function connect(session: HappyViewSession): void {
  if (connected === session) return;
  connected = session;
  const send = sessionSend(session);
  const configCache: { read: Promise<unknown> | null } = { read: null };
  const adapter = (running?: string) =>
    createHappyViewAdapter({
      send,
      configCache,
      ruleEdits: atLeast(running, RULE_EDITS_SINCE),
      rateLimitToggle: atLeast(running, RATE_LIMIT_TOGGLE_SINCE),
      spaceConsent: atLeast(running, SPACE_CONSENT_SINCE),
      rateLimitOff: atLeast(running, RATE_LIMIT_OFF_SINCE),
      identityModes: atLeast(running, IDENTITY_MODES_SINCE),
    });
  const first = adapter();
  instance.set({ api: first, viewerDid: session.did });
  first
    .getRunningVersion()
    .then((running) => {
      if (connected !== session || !running) return;
      instance.set((current) => current && { ...current, api: adapter(running) });
    })
    .catch(() => {});
  first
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
