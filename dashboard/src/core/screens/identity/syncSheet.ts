import { openDialog } from "@happyview/design-system/behaviors";
import type { ServiceIdentity } from "../../data/types";
import { errorWords } from "../../dom/errors";
import { ariaDisabled, frag, loading } from "../../dom/h";
import type { CoreInstance } from "../../shell/instance";
import { markServicesSynced } from "./rules";

/**
 * Publishing the service entries to the DID document (HappyView's Sync):
 * a did:plc's is signed with its rotation key at once; an attached
 * account's needs the code it's emailed. Entries removed here are removed
 * from the document too. Returns the opener.
 */
export function syncSheet(root: HTMLElement, { api, basePath }: CoreInstance, synced: () => void, signal: AbortSignal): (identity: ServiceIdentity) => void {
  const dialog = root.querySelector<HTMLDialogElement>("#si-sync")!;
  const $ = <E extends Element>(selector: string) => dialog.querySelector<E>(selector)!;
  const note = $<HTMLElement>("[data-slot=note]");
  const error = $<HTMLElement>("[data-slot=error]");
  const code = $<HTMLInputElement>("#si-sync-code");
  const resend = $<HTMLButtonElement>("[data-action=resend]");
  const submit = $<HTMLButtonElement>("[data-action=submit]");
  const sync = $<HTMLButtonElement>("[data-action=sync]");
  let busy: HTMLButtonElement | null = null;
  let requested = false;

  const say = (text: string | null) => {
    note.textContent = text ?? "";
    note.hidden = !text;
  };
  const fail = (cause: unknown) => {
    error.replaceChildren(frag(errorWords(cause)));
    error.hidden = !cause;
  };
  const syncButtons = () => ariaDisabled(submit, !code.value.trim() || (busy !== null && busy !== submit));

  const run = async (press: HTMLButtonElement, action: () => Promise<void>) => {
    if (busy) return;
    busy = press;
    dialog.setAttribute("aria-busy", "true");
    loading(press, true);
    fail(null);
    try {
      await action();
    } catch (cause) {
      fail(cause ?? new Error("That didn't work. Try again."));
    } finally {
      loading(press, false);
      dialog.removeAttribute("aria-busy");
      busy = null;
      syncButtons();
    }
  };
  const done = () => {
    markServicesSynced(basePath);
    code.value = "";
    requested = false;
    dialog.close("done");
    synced();
  };

  code.addEventListener("input", syncButtons, { signal });
  resend.addEventListener("click", () => void run(resend, async () => (await api.requestSyncCode(), say("Another code was emailed."))), { signal });
  submit.addEventListener(
    "click",
    () => {
      if (!code.value.trim()) return;
      void run(submit, async () => (await api.submitSyncCode(code.value.trim()), done()));
    },
    { signal },
  );
  sync.addEventListener("click", () => void run(sync, async () => (await api.syncPlc(), done())), { signal });
  dialog.addEventListener(
    "hv-dialog-close",
    () => {
      fail(null);
      say(null);
      code.value = "";
      requested = false;
    },
    { signal },
  );

  return (identity) => {
    const attached = identity.mode === "attach_account";
    $<HTMLElement>("[data-slot=did]").textContent = identity.did ?? "";
    for (const part of dialog.querySelectorAll<HTMLElement>("[data-when]")) part.hidden = part.dataset.when !== (attached ? "attached" : "plc");
    syncButtons();
    openDialog(dialog);
    // An attached account is emailed its code when the sheet opens, once.
    if (attached && !requested) {
      requested = true;
      void run(resend, async () => (await api.requestSyncCode(), say("A code was emailed to the account's address.")));
    }
  };
}
