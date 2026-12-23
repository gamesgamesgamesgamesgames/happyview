import { openDialog } from "@happyview/design-system/behaviors";
import { host, type NavigationBlocker } from "./host";

/**
 * Asks before unsaved changes are left behind (core's UnsavedGuard), in
 * UnsavedDialog.astro. It holds every way out through the host's blocker, and
 * the browser's own warning covers closing or reloading the tab. Paths the
 * form spans (`keep`) aren't ways out. The returned function turns it on
 * while the form has changes.
 */
export function unsavedGuard(dialog: HTMLDialogElement, onDiscard: () => void, signal: AbortSignal, keep: (path: string) => boolean = () => false): (when: boolean) => void {
  let on = false;
  let pending: (() => void) | null = null;
  const warn = (event: BeforeUnloadEvent) => {
    event.preventDefault();
    event.returnValue = "";
  };
  const hold: NavigationBlocker = (to, proceed) => {
    if (to !== null && keep(to.split("?")[0]!)) return false;
    pending = proceed;
    openDialog(dialog, document.activeElement);
    return true;
  };
  const set = (when: boolean) => {
    if (when === on) return;
    on = when;
    if (when) {
      host().setBlocker(hold);
      window.addEventListener("beforeunload", warn);
    } else {
      if (host().blocker() === hold) host().setBlocker(null);
      window.removeEventListener("beforeunload", warn);
    }
  };
  dialog.querySelector("[data-confirm]")!.addEventListener(
    "click",
    () => {
      const proceed = pending;
      pending = null;
      onDiscard();
      set(false);
      dialog.close("confirm");
      proceed?.();
    },
    { signal },
  );
  dialog.addEventListener("hv-dialog-close", () => (pending = null), { signal });
  signal.addEventListener("abort", () => set(false));
  return set;
}
