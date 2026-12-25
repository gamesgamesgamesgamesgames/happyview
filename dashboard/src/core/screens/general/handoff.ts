import { HANDOFF_SETTINGS, type HandoffSettingKey } from "../../data/api";

export const SCOPE = "settings";

export const LABELS: Record<HandoffSettingKey, { label: string; help: string }> = {
  "space_handoff.rotation_keys": { label: "Add rotation keys", help: "Admins with Manage space identity can add a rotation key to a space's DID." },
  "space_handoff.plc_operations": { label: "Change DID documents", help: "Admins with Manage space identity can sign any other PLC operation for a space's DID." },
  "space_handoff.key_export": { label: "Export rotation keys", help: "Super admins can export this instance's rotation key for a space's DID." },
  "space_handoff.migrate": { label: "Hand off spaces", help: "Admins with Manage space identity can move a space to another PDS, and bring it back." },
  "space_handoff.legacy_migrate": { label: "Creators' moves", help: "Creators can move a space on their own DID to their own PDS." },
  "space_handoff.owner_rotation_keys": { label: "Creators' rotation keys", help: "Creators can add their own rotation key to a space's DID, from this instance's own page." },
};

export const KEYS = Object.keys(HANDOFF_SETTINGS) as HandoffSettingKey[];

/** Whether a hand-off setting's stored value turns it on. Anything else reads as off, as the instance reads it. */
export function handoffSettingOn(key: HandoffSettingKey, stored: string | undefined) {
  return stored?.trim() === HANDOFF_SETTINGS[key];
}
