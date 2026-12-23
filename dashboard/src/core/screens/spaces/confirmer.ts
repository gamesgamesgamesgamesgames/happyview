import type { AdminApi } from "../../data/api";
import { keepDraft, needsReauth, reauthAction, type SpaceIdentityDraft } from "./spaceIdentity";

/**
 * Runs an action; where the instance wants a fresh sign-in for it, keeps
 * the draft under `scope` (a space's id, or `settings`) and sends the
 * browser to sign in, coming back to this page.
 */
export function confirmer(api: AdminApi, scope: string) {
  return async <T>(kept: SpaceIdentityDraft, act: () => Promise<T>, target: string = scope): Promise<T | undefined> => {
    try {
      return await act();
    } catch (cause) {
      if (!needsReauth(cause)) throw cause;
      keepDraft(scope, kept);
      window.location.assign(await api.spaceIdentity.reauthSignIn(reauthAction(kept.kind, target), window.location.href));
      return new Promise<never>(() => {});
    }
  };
}
