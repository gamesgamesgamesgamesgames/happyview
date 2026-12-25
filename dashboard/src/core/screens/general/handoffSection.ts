import { openDialog } from "@happyview/design-system/behaviors";
import { HANDOFF_SETTINGS, SPACE_IDENTITY_UNAVAILABLE, type AdminApi, type HandoffSettingKey, type HandoffSettingValue } from "../../data/api";
import type { InstanceSetting } from "../../data/types";
import { confirming } from "../../dom/confirm";
import { switchRow } from "../../dom/controls";
import { h, redraw } from "../../dom/h";
import { confirmer } from "../spaces/confirmer";
import { takeDraft } from "../spaces/spaceIdentity";
import type { Viewer } from "../team/viewer";
import { handoffSettingOn, KEYS, LABELS, SCOPE } from "./handoff";

/**
 * Who may use each space hand-off tool. Each is off until a super admin
 * turns it on here, one at a time, signing in again for each change; a
 * change waiting on that sign-in opens again on the way back.
 */
export function handoffSection(
  slot: HTMLElement,
  api: AdminApi,
  dialog: HTMLDialogElement,
  changed: () => void,
  signal: AbortSignal,
): (settings: InstanceSetting[], viewer: Viewer) => void {
  const confirmed = confirmer(api, SCOPE);
  const writable = api.capabilities.spaceIdentity;
  const confirm = dialog.querySelector<HTMLButtonElement>("[data-confirm]")!;
  const cancel = dialog.querySelector<HTMLButtonElement>("[data-hv-close=cancel]")!;
  const body = dialog.querySelector<HTMLElement>("[data-slot=handoff-body]")!;
  let pending: { key: HandoffSettingKey; value: HandoffSettingValue } | null = null;
  let asked: HandoffSettingKey | null = null;

  const ask = (next: { key: HandoffSettingKey; value: HandoffSettingValue }, opener: Element | null) => {
    pending = next;
    asked = next.key;
    const on = next.value !== "off";
    const { label, help } = LABELS[next.key];
    dialog.querySelector(".hv-dialog-title")!.textContent = on ? `Turn on ${label}` : `Turn off ${label}`;
    confirm.querySelector(".hv-button-body > span:last-child")!.textContent = on ? "Turn on" : "Turn off";
    confirm.classList.toggle("hv-button--danger", on);
    confirm.classList.toggle("hv-button--primary", !on);
    cancel.toggleAttribute("autofocus", on);
    body.textContent = on ? help : "";
    body.closest<HTMLElement>(".hv-dialog-body")!.hidden = !on;
    if (on) dialog.setAttribute("aria-describedby", body.closest(".hv-dialog-body")!.id);
    else dialog.removeAttribute("aria-describedby");
    openDialog(dialog, opener);
  };

  confirming(
    dialog,
    async () => {
      if (!pending) return;
      const change = pending;
      await confirmed({ kind: "setting", ...change }, () => api.spaceIdentity.setHandoffSetting(change.key, change.value), change.key);
      changed();
    },
    // A change kept through a sign-in opened on its own: focus goes back to its switch.
    { after: () => (asked ? slot.querySelector<HTMLElement>(`[data-keep="handoff-${asked}"]`) : null) },
    signal,
  );
  dialog.addEventListener("hv-dialog-close", () => (pending = null), { signal });

  let restored = false;
  return (settings, viewer) => {
    const stored = new Map(settings.map((s) => [s.key, s.value]));
    const canEdit = writable && viewer.all;
    redraw(
      slot,
      h(
        "section",
        { class: "hv-section", "aria-labelledby": "settings-space-handoff" },
        h("h2", { id: "settings-space-handoff", class: "hv-section-title" }, "space hand-off"),
        !writable && h("p", { class: "hv-notice", role: "note" }, SPACE_IDENTITY_UNAVAILABLE),
        KEYS.map((key) =>
          switchRow({
            label: LABELS[key].label,
            description: LABELS[key].help,
            checked: handoffSettingOn(key, stored.get(key)),
            disabled: !canEdit,
            keep: `handoff-${key}`,
            onChange: (next) => ask({ key, value: next ? HANDOFF_SETTINGS[key] : "off" }, document.activeElement),
          }),
        ),
      ),
    );
    if (restored) return;
    restored = true;
    const kept = takeDraft(SCOPE, ["setting"] as const);
    if (kept) ask({ key: kept.key, value: kept.value }, null);
  };
}
