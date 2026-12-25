import type { KeyRotation, SigningKeyStatus } from "../../data/types";
import { plural } from "../../format";

export const KEY_TONES: Record<SigningKeyStatus, "success" | "accent" | "warning" | "neutral"> = {
  current: "success",
  pending: "accent",
  retiring: "warning",
  revoked: "neutral",
};

/** A kid, short enough for a title. */
export const shortKid = (kid: string) => kid.slice(0, 8);

/** Sessions from before key pinning, which no rotation can end. Empty when there are none. */
export function orphanNote(sessions: number): string {
  return sessions > 0 ? ` ${plural(sessions, "session")} from before key pinning can't be ended by this or any rotation.` : "";
}

/** A rotation's outcome, for its toast. `previous` is the key that was signing. */
export function rotationNote(result: KeyRotation, previous?: string): string {
  const lead =
    result.status === "pending"
      ? `Key ${shortKid(result.kid)} takes over ${result.activatesAt ? `at ${new Date(result.activatesAt).toLocaleTimeString()}` : "shortly"}.`
      : previous && previous !== result.kid
        ? `Key ${shortKid(result.kid)} is signing now. Key ${shortKid(previous)} is still published and keeps its sessions: revoke it to end them.`
        : `Key ${shortKid(result.kid)} is signing now.`;
  return lead + orphanNote(result.orphanedSessions);
}
