import { errorWords } from "./errors";
import { ariaDisabled, frag, loading } from "./h";

/**
 * Runs a design-system dialog's `[data-confirm]`: held open while `run`
 * works, closed on success, and the refusal said in `[data-slot=error]`.
 */
export function confirming(
  dialog: HTMLDialogElement,
  run: () => Promise<void>,
  { ready = () => true, enter = false, after }: { ready?: () => boolean; enter?: boolean; after?: () => HTMLElement | null },
  signal: AbortSignal,
): void {
  const confirm = dialog.querySelector<HTMLButtonElement>("[data-confirm]")!;
  const error = dialog.querySelector<HTMLElement>("[data-slot=error]")!;
  // Where core's ConfirmDialog says it: after the dialog's body, not in it.
  const body = error.closest(".hv-dialog-body");
  if (body) body.after(error);
  let busy = false;
  const sync = () => ariaDisabled(confirm, busy || !ready());
  const hold = (on: boolean) => {
    busy = on;
    if (on) dialog.setAttribute("aria-busy", "true");
    else dialog.removeAttribute("aria-busy");
    loading(confirm, on);
    sync();
  };
  const go = async () => {
    if (busy || !ready()) return;
    hold(true);
    error.hidden = true;
    error.replaceChildren();
    try {
      await run();
    } catch (cause) {
      hold(false);
      error.replaceChildren(frag(errorWords(cause ?? new Error("That didn't work. Try again."))));
      error.hidden = false;
      return;
    }
    hold(false);
    // The design system returns focus to the opener as it closes; this goes after it.
    dialog.addEventListener("hv-dialog-close", () => after?.()?.focus(), { once: true, signal });
    dialog.close("confirm");
  };
  confirm.addEventListener("click", () => void go(), { signal });
  dialog.addEventListener("input", sync, { signal });
  // Fields filled in as it opens (a draft kept through a sign-in) count too.
  const opening = new MutationObserver(sync);
  opening.observe(dialog, { attributes: true, attributeFilter: ["open"] });
  signal.addEventListener("abort", () => opening.disconnect());
  dialog.addEventListener(
    "keydown",
    (event) => {
      const target = event.target as HTMLInputElement;
      if (enter && event.key === "Enter" && target.tagName === "INPUT" && !["checkbox", "radio", "button", "submit"].includes(target.type)) {
        event.preventDefault();
        void go();
      }
    },
    { signal },
  );
  dialog.addEventListener(
    "hv-dialog-close",
    () => {
      error.hidden = true;
      error.replaceChildren();
      for (const field of dialog.querySelectorAll<HTMLInputElement>("input")) {
        if (field.type === "checkbox" || field.type === "radio") field.checked = false;
        else if (!["hidden", "button", "submit"].includes(field.type)) field.value = "";
      }
      sync();
    },
    { signal },
  );
  sync();
}
