import { openDialog } from "@happyview/design-system/behaviors";
import type { OAuthKey } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { button, emptyState, fact, h, redraw, skeleton } from "../../dom/h";
import { failed, resource, staleNotice } from "../../dom/resource";
import { formatCount, plural } from "../../format";
import type { CoreInstance } from "../../shell/instance";
import { toast } from "../../ui/toasts";
import { focusToolbar } from "../toolbar";
import { KEY_TONES, rotationNote, shortKid } from "./signingKeys";

/**
 * The instance's OAuth signing keys (GET /admin/oauth/instance-key). Rotate
 * is safe and publishes a key that takes over in about 75 minutes; "switch
 * now" is for a leaked key. Revoke ends every session the key signed, so it
 * asks first, and the current key can't be revoked.
 */
export function keysPanel(panel: HTMLElement, root: HTMLElement, { api, basePath }: CoreInstance, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const rotate = panel.querySelector<HTMLButtonElement>("[data-action=rotate]")!;
  const slot = panel.querySelector<HTMLElement>("[data-slot=keys]")!;
  const rotating = $<HTMLDialogElement>("#si-rotate");
  const immediate = rotating.querySelector<HTMLInputElement>("[data-field=immediate]")!;
  const revoking = $<HTMLDialogElement>("#si-revoke");
  const keys = resource(() => api.listOAuthKeys(), draw, signal, {
    basePath,
    key: "oauth-keys",
  });
  let revokeFor: OAuthKey | null = null;

  const found = (status: OAuthKey["status"]) => {
    const loaded = keys.get();
    return loaded.status === "ready" ? loaded.data.find((k) => k.status === status) : undefined;
  };

  const describeRotation = () => {
    const pending = found("pending");
    const now = immediate.checked;
    rotating.querySelector(".hv-dialog-title")!.textContent = pending ? `Switch to pending key ${shortKid(pending.kid)}?` : "Rotate the signing key?";
    rotating.querySelector("[data-slot=text]")!.textContent = now
      ? `${pending ? "The pending key" : "A new key"} signs from now on. The current key moves to retiring and stays published until you revoke it.`
      : pending
        ? `It already takes over at ${pending.activatesAt ? new Date(pending.activatesAt).toLocaleTimeString() : "its set time"}. Switch now only for a leaked key.`
        : "The new key starts signing in about 75 minutes, once servers have seen it. Nobody is signed out.";
    rotating.querySelector<HTMLElement>("[data-slot=warning]")!.hidden = !now;
    const confirm = rotating.querySelector<HTMLButtonElement>("[data-confirm]")!;
    confirm.classList.toggle("hv-button--danger", now);
    confirm.classList.toggle("hv-button--primary", !now);
    confirm.querySelector(".hv-button-body > span:last-child")!.textContent = now ? "Switch now" : "Rotate key";
  };
  immediate.addEventListener("change", describeRotation, { signal });
  rotating.addEventListener(
    "hv-dialog-close",
    () => {
      immediate.checked = false;
      describeRotation();
    },
    { signal },
  );
  rotate.addEventListener(
    "click",
    () => {
      describeRotation();
      openDialog(rotating);
    },
    { signal },
  );
  rotating.setAttribute("aria-describedby", "si-rotate-text");
  confirming(
    rotating,
    async () => {
      const result = await api.rotateOAuthKey(immediate.checked);
      toast(rotationNote(result, found("current")?.kid));
      keys.reload();
    },
    {},
    signal,
  );

  confirming(
    revoking,
    async () => {
      if (!revokeFor) return;
      const { sessionsDestroyed } = await api.revokeOAuthKey(revokeFor.kid);
      toast(`Ended ${plural(sessionsDestroyed, "session")}.`);
      keys.reload();
    },
    { after: focusToolbar },
    signal,
  );
  const askRevoke = (key: OAuthKey) => {
    revokeFor = key;
    revoking.querySelector(".hv-dialog-title")!.textContent = `Revoke key ${shortKid(key.kid)}?`;
    revoking.querySelector("[data-slot=text]")!.textContent = `It's unpublished now. ${
      key.sessionCount > 0 ? `The ${plural(key.sessionCount, "session")} it signed end, and those people have to sign in again.` : "No sessions use it."
    }`;
    openDialog(revoking);
  };

  const row = (key: OAuthKey) =>
    h(
      "li",
      null,
      h(
        "article",
        {
          class: "hv-row",
          "data-muted": key.status === "revoked" ? "true" : undefined,
        },
        h(
          "div",
          { class: "hv-row-main" },
          h(
            "div",
            { class: "hv-row-head" },
            h("h2", { class: "hv-row-title hv-mono" }, key.kid),
            h("span", { class: "hv-inline" }, badge(key.status, KEY_TONES[key.status])),
          ),
          h(
            "dl",
            { class: "hv-facts" },
            fact("created at", stacked(key.createdAt)),
            key.activatesAt && fact("takes over", stacked(key.activatesAt)),
            fact(key.status === "revoked" ? "sessions ended" : "sessions", h("span", { class: "hv-num" }, formatCount(key.sessionCount))),
          ),
          h(
            "div",
            { class: "hv-row-foot" },
            (key.status === "pending" || key.status === "retiring") &&
              button(
                {
                  variant: "danger",
                  "aria-label": `Revoke key ${shortKid(key.kid)}`,
                  "data-keep": `revoke ${key.kid}`,
                  onclick: () => askRevoke(key),
                },
                "Revoke",
              ),
          ),
        ),
      ),
    );

  function draw() {
    const loaded = keys.get();
    rotate.hidden = loaded.status === "error";
    if (loaded.status === "loading") return redraw(slot, skeleton("Loading keys…", 3));
    if (loaded.status === "error") return redraw(slot, failed("the signing keys", loaded, keys.reload));
    redraw(slot, [
      staleNotice(loaded, keys.reload),
      loaded.data.length === 0 ? emptyState("No signing keys yet") : h("ul", { class: "hv-rows", "aria-label": "OAuth signing keys" }, loaded.data.map(row)),
    ]);
  }
  draw();
}
