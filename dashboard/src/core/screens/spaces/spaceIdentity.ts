import { AdminApiError, type HandoffSettingKey, type HandoffSettingValue } from "../../data/api";
import type { RotationKeyHolder, SpaceIdentity, SpaceIdentityChange, SpaceIdentityChanges } from "../../data/types";
import type { SpaceTab } from "../../routes";

export const HOLDER_LABELS: Record<RotationKeyHolder, string> = {
  happyview: "this instance",
  creator: "creator",
  other: "other",
};

/** The action a sign-in confirms, as the instance names it (`rotation-keys:<space id>`). */
export type SpaceIdentityAction = SpaceIdentityDraft["kind"];

/** `handoff-cancel` names the hand-off, and `setting` the setting; every other action names the space. */
export const reauthAction = (kind: SpaceIdentityAction, target: string) => `${kind}:${target}`;

export function needsReauth(error: unknown): boolean {
  return error instanceof AdminApiError && error.code === "ReauthRequired";
}

/** One line per part an operation changes. */
export function describeChange(change: SpaceIdentityChange): string[] {
  const lines: string[] = [];
  for (const key of change.rotationKeysAdded) lines.push(`Adds rotation key ${key}`);
  for (const key of change.rotationKeysRemoved) lines.push(`Removes rotation key ${key}`);
  if (change.rotationKeysReordered) lines.push("Reorders the rotation keys");
  if (change.verificationMethodsChanged.length) lines.push(`Changes verification methods: ${change.verificationMethodsChanged.join(", ")}`);
  if (change.servicesChanged.length) lines.push(`Changes services: ${change.servicesChanged.join(", ")}`);
  if (change.alsoKnownAsChanged) lines.push("Changes also known as");
  if (change.relinquishes) lines.push("Drops this instance's rotation key");
  return lines;
}

/** The DID document's editable parts, as an operation's starting point. */
export function documentOf(identity: SpaceIdentity): SpaceIdentityChanges {
  return {
    rotationKeys: identity.rotationKeys.map((k) => k.key),
    verificationMethods: identity.verificationMethods,
    services: identity.services,
    alsoKnownAs: identity.alsoKnownAs,
  };
}

const PARTS = new Set(["rotationKeys", "verificationMethods", "services", "alsoKnownAs"]);

/** The operation typed into the editor, or what's wrong with it. */
export function parseChanges(text: string): { changes: SpaceIdentityChanges } | { error: string } {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return { error: "This isn't valid JSON." };
  }
  if (!value || typeof value !== "object" || Array.isArray(value)) return { error: "Write an object." };
  const unknown = Object.keys(value).filter((k) => !PARTS.has(k));
  if (unknown.length) return { error: `Only rotationKeys, verificationMethods, services and alsoKnownAs can change (not ${unknown.join(", ")}).` };
  return { changes: value as SpaceIdentityChanges };
}

/** Where a rotation key can go: 0 is the highest authority, `count` after the last. */
export function keyPositions(count: number): { value: string; label: string }[] {
  return Array.from({ length: count + 1 }, (_, i) => ({
    value: String(i),
    label: i === 0 ? "1 (highest authority)" : i === count ? `${i + 1} (lowest)` : String(i + 1),
  }));
}

/**
 * What was typed before a sign-in sent the browser away, so the dialog
 * opens again with it. The exported key is never kept.
 */
export type SpaceIdentityDraft =
  | { kind: "rotation-keys"; key: string; position: number; confirmDid: string }
  | { kind: "operations"; text: string; confirmDid: string; relinquish: boolean; acknowledgeWarnings: boolean }
  | { kind: "export"; confirmDid: string }
  /** The invite code isn't kept: it's typed again. */
  | { kind: "handoff"; targetPds: string; confirmDid: string; confirmNewMembersNeedSpacesPds: boolean; confirmDropPublishedMembers: boolean }
  | { kind: "handoff-cancel" | "undelegate" | "move-cancel" | "move-finish" | "move-abandon"; confirmDid: string }
  | { kind: "move-release"; confirmDid: string; checked: string }
  | { kind: "setting"; key: HandoffSettingKey; value: HandoffSettingValue };

const DRAFT_KEY = "hv-space-identity-draft";

export function keepDraft(spaceId: string, draft: SpaceIdentityDraft, storage: Storage | undefined = globalThis.sessionStorage) {
  try {
    storage?.setItem(DRAFT_KEY, JSON.stringify({ spaceId, draft }));
  } catch {
    // Storage refused: the dialog just opens empty.
  }
}

/** The draft kept for this space, once, if it's one of `kinds`. */
export function takeDraft<K extends SpaceIdentityAction>(
  spaceId: string,
  kinds: readonly K[],
  storage: Storage | undefined = globalThis.sessionStorage,
): Extract<SpaceIdentityDraft, { kind: K }> | null {
  try {
    const raw = storage?.getItem(DRAFT_KEY);
    if (!raw) return null;
    const kept = JSON.parse(raw) as { spaceId: string; draft: SpaceIdentityDraft };
    if (kept.spaceId !== spaceId || !(kinds as readonly string[]).includes(kept.draft.kind)) return null;
    storage?.removeItem(DRAFT_KEY);
    return kept.draft as Extract<SpaceIdentityDraft, { kind: K }>;
  } catch {
    return null;
  }
}

export const IDENTITY_ACTIONS = ["rotation-keys", "operations", "export"] as const;

export const OPERATION_TONES: Record<string, "success" | "warning" | "danger" | "neutral"> = { submitted: "success", pending: "warning", failed: "danger" };

export const SPACE_TAB_LABELS: Record<SpaceTab, string> = {
  overview: "Overview",
  records: "Records",
  identity: "Identity",
  hosting: "Hosting",
};
