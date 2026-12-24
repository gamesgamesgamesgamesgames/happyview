import type { AdminApi } from "../../data/api";
import { devLoopback, safeUrl } from "../../safeUrl";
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
      const signIn = safeUrl(await api.spaceIdentity.reauthSignIn(reauthAction(kept.kind, target), window.location.href), {
        sameOrigin: window.location.origin,
        allowLoopbackHttp: devLoopback(),
      });
      if (!signIn) throw new Error("The instance sent a sign-in address the dashboard can't open.");
      window.location.assign(signIn);
      return new Promise<never>(() => {});
    }
  };
}
