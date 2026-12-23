import { AdminApiError, type AdminApi } from "../../core/data/api";
import { createStore } from "../../core/store";
import { instance } from "./instance";

/**
 * Whether the instance takes the signed-in account, read once per
 * connection from its setup status. An account it refuses as "not a user"
 * gets the gate's refusal, and setup still to finish sends the viewer to
 * /setup. An admin without settings:manage can't read the status, so isn't
 * sent anywhere.
 */
export type Admission = { status: "checking" } | { status: "in"; setupComplete: boolean | null } | { status: "refused"; did: string | null };

export const admission = createStore<Admission>({ status: "checking" });

export const isNotAUser = (cause: unknown) => cause instanceof AdminApiError && cause.status === 403 && /not a user/i.test(cause.message);

let checked: AdminApi | undefined;
let round = 0;

export function admit(api: AdminApi, did: string | null): void {
  const mine = ++round;
  admission.set({ status: "checking" });
  api.identitySetup.status().then(
    (status) => mine === round && admission.set({ status: "in", setupComplete: status.complete }),
    (cause: unknown) => mine === round && admission.set(isNotAUser(cause) ? { status: "refused", did } : { status: "in", setupComplete: null }),
  );
}

instance.subscribe(() => {
  const current = instance.get();
  if (!current) {
    checked = undefined;
    round += 1;
    admission.set({ status: "checking" });
    return;
  }
  // The version-gated adapter replaces the first one on the same connection: one check is enough.
  if (checked) return;
  checked = current.api;
  admit(current.api, current.viewerDid ?? null);
});

/** Setup finished on /setup: the rest of the dashboard opens. */
export function setupDone(): void {
  admission.set((current) => (current.status === "in" ? { ...current, setupComplete: true } : current));
}
