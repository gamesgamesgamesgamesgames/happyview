import { openDialog } from "@happyview/design-system/behaviors";
import { AdminApiError, type IdentitySetupStatus } from "../../data/api";
import type { ServiceIdentity } from "../../data/types";
import { errorWords, refusal } from "../../dom/errors";
import { ariaDisabled, button, h, loading, redraw } from "../../dom/h";
import type { CoreInstance } from "../../shell/instance";
import { toast } from "../../ui/toasts";
import { hostChecks, hostPicker } from "./hostPicker";

/**
 * Choosing a did:web's domain after setup (hv#623): moving a chosen one to
 * another domain (the instance asks for the current DID typed, and keeps
 * the key and setup), or giving a did:web from before one. Returns the opener.
 */
export function didWebSheet(root: HTMLElement, { api }: CoreInstance, changed: () => void, signal: AbortSignal): (identity: ServiceIdentity) => void {
  const dialog = root.querySelector<HTMLDialogElement>("#si-domain")!;
  const $ = <E extends Element>(selector: string) => dialog.querySelector<E>(selector)!;
  const lead = $<HTMLElement>("[data-slot=lead]");
  const hostsSlot = $<HTMLElement>("[data-slot=hosts]");
  const confirmBlock = $<HTMLElement>("[data-slot=confirm]");
  const typed = $<HTMLInputElement>("#si-domain-did");
  const error = $<HTMLElement>("[data-slot=error]");
  const use = $<HTMLButtonElement>("[data-action=use]");
  const checks = hostChecks(api, draw, signal);
  let identity: ServiceIdentity | null = null;
  let status: IdentitySetupStatus["didWeb"] | undefined;
  let statusFailure: unknown = null;
  let host: string | null = null;
  let confirm: string | null = null;
  let busy = false;
  let round = 0;

  const read = () => {
    const mine = ++round;
    status = undefined;
    statusFailure = null;
    checks.stop();
    draw();
    api.identitySetup.status().then(
      (s) => {
        if (signal.aborted || mine !== round) return;
        status = s.didWeb ?? { hosts: [], chosen: null };
        checks.run(status.hosts.map((x) => x.host));
        draw();
      },
      (cause: unknown) => {
        if (signal.aborted || mine !== round) return;
        statusFailure = cause ?? new Error("Couldn't read the instance's domains.");
        draw();
      },
    );
  };

  function sync() {
    const typedOk = confirm === null || typed.value.trim() === identity?.did;
    ariaDisabled(use, busy || !host || !typedOk);
    use.classList.toggle("hv-button--danger", confirm !== null);
    use.classList.toggle("hv-button--primary", confirm === null);
    use.querySelector(".hv-button-body > span:last-child")!.textContent = host ? `Use ${host}` : "Use this domain";
  }

  function draw() {
    const pinned = (status?.chosen ?? null) !== null;
    dialog.querySelector(".hv-dialog-title")!.textContent = pinned ? "Change the did:web's domain" : "Choose the did:web's domain";
    lead.hidden = pinned;
    redraw(
      hostsSlot,
      statusFailure
        ? h(
            "div",
            { class: "hv-stack" },
            refusal(statusFailure),
            h("div", { class: "hv-section-actions" }, button({ onclick: read, "data-keep": "retry" }, "Try again")),
          )
        : !status
          ? h("p", { role: "status" }, "Reading the instance's domains…")
          : hostPicker({
              hosts: status.hosts,
              checks: checks.get(),
              value: host,
              current: status.chosen,
              onRetry: checks.retry,
              onChange: (next) => {
                host = next;
                confirm = null;
                typed.value = "";
                fail(null);
                draw();
              },
            }),
    );
    confirmBlock.hidden = confirm === null;
    $<HTMLElement>("[data-slot=warning]").textContent = confirm ?? "";
    $<HTMLElement>("[data-slot=typed-label]").textContent = `Type ${identity?.did ?? ""} to continue`;
    sync();
  }

  const fail = (cause: unknown) => {
    redraw(error, cause ? errorWords(cause) : null);
    error.hidden = !cause;
  };

  typed.addEventListener("input", sync, { signal });
  use.addEventListener(
    "click",
    () => {
      if (busy || use.getAttribute("aria-disabled") === "true" || !host) return;
      const chosen = host;
      busy = true;
      dialog.setAttribute("aria-busy", "true");
      loading(use, true);
      fail(null);
      api.identitySetup
        .changeMode("did_web", undefined, {
          expectedMode: "did_web",
          didWebHost: chosen,
          confirmDid: confirm !== null ? typed.value.trim() : undefined,
        })
        .then(
          () => {
            if (signal.aborted) return;
            toast(`The did:web now uses ${chosen}.`);
            settle();
            dialog.close("confirm");
            changed();
          },
          (cause: unknown) => {
            if (signal.aborted) return;
            settle();
            // Moving a chosen did:web: the instance says what's lost, and asks for the DID typed.
            if (cause instanceof AdminApiError && cause.code === "confirm" && confirm === null) {
              confirm = cause.message;
              draw();
              typed.focus();
            } else fail(cause ?? new Error("That didn't work. Try again."));
          },
        );
    },
    { signal },
  );
  const settle = () => {
    busy = false;
    dialog.removeAttribute("aria-busy");
    loading(use, false);
    sync();
  };
  dialog.addEventListener(
    "hv-dialog-close",
    () => {
      round += 1;
      checks.stop();
      host = null;
      confirm = null;
      typed.value = "";
      fail(null);
    },
    { signal },
  );

  return (next) => {
    identity = next;
    host = null;
    confirm = null;
    typed.value = "";
    fail(null);
    read();
    openDialog(dialog);
  };
}
