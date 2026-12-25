import type { SpaceHandoff, SpaceHosting } from "../../data/types";

export const HOSTING_ACTIONS = ["handoff", "handoff-cancel", "undelegate", "move-cancel", "move-finish", "move-abandon", "move-release"] as const;
export type HostingAction = (typeof HOSTING_ACTIONS)[number];

export const HOSTING: Record<SpaceHosting, { label: string; tone: "success" | "warning" | "neutral" }> = {
  hosted: { label: "here", tone: "success" },
  handing_off: { label: "moving", tone: "warning" },
  delegated: { label: "on another PDS", tone: "neutral" },
};

export const STATE_TONES: Record<string, "success" | "warning" | "danger" | "neutral"> = { active: "warning", cancelling: "warning", completed: "success", failed: "danger" };

export type Simple = Exclude<HostingAction, "handoff" | "move-release">;

/** The dialog for each one-step action: its title, what it does, and its button. */
export const SIMPLE: Record<Simple, { title: string; body: string; confirmLabel: string; tone: "danger" | "default" }> = {
  "handoff-cancel": {
    title: "Cancel the hand-off",
    body: "The space comes back to this instance. If its DID already points at the other PDS, the instance signs it back.",
    confirmLabel: "Cancel hand-off",
    tone: "danger",
  },
  undelegate: {
    title: "Host the space here again",
    body: "The instance signs the space's DID back to itself and serves the space again.",
    confirmLabel: "Host here",
    tone: "danger",
  },
  "move-cancel": {
    title: "Cancel the move",
    body: "Nothing has been sent to the creator's PDS yet. The space stays here.",
    confirmLabel: "Cancel move",
    tone: "danger",
  },
  "move-finish": {
    title: "Finish the move",
    body: "The repo already on the creator's PDS is taken as it is. The creator's records here are kept aside, and the space is served from their PDS.",
    confirmLabel: "Finish move",
    tone: "danger",
  },
  "move-abandon": {
    title: "Abandon the move",
    body: "The copy this move made on the creator's PDS is deleted, once it's shown to be the move's own, and the space is hosted here again.",
    confirmLabel: "Abandon move",
    tone: "danger",
  },
};

/** What an admin can do with the space's hosting as it stands. */
export function hostingActions(hosting: SpaceHosting, handoff: SpaceHandoff | null): HostingAction[] {
  const active = handoff && (handoff.state === "active" || handoff.state === "cancelling") ? handoff : null;
  if (!active) return hosting === "hosted" ? ["handoff"] : ["undelegate"];
  if (active.state === "cancelling") return [];
  if (active.kind !== "user_authority") return ["handoff-cancel"];
  if (active.move?.heldAt) return ["move-finish", "move-release", "move-abandon"];
  return active.move?.importStartedAt ? ["move-abandon"] : ["move-cancel", "move-abandon"];
}

export const HOSTING_LABELS: Record<HostingAction, string> = {
  handoff: "Hand off",
  "handoff-cancel": "Cancel hand-off",
  undelegate: "Host here again",
  "move-cancel": "Cancel move",
  "move-finish": "Finish move",
  "move-release": "Release",
  "move-abandon": "Abandon move",
};
