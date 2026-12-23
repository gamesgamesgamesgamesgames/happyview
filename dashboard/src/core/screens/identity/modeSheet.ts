import { openDialog } from "@happyview/design-system/behaviors";
import { confirmAccount } from "../../data/actors";
import { AdminApiError, type IdentityMode, type IdentitySetupStatus } from "../../data/api";
import type { ServiceIdentity } from "../../data/types";
import { errorWords, refusal } from "../../dom/errors";
import { ariaDisabled, button, h, loading, redraw, type Child } from "../../dom/h";
import type { CoreInstance } from "../../shell/instance";
import { actorTypeahead } from "../../ui/typeahead";
import { didWebFor, hostOfUrl } from "./didWebChecks";
import { hostChecks, hostPicker } from "./hostPicker";
import { firstUsable, hostToSend, MODES, needsTypedDid } from "./rules";

/**
 * Changing the service identity's mode (Trezy, Dec 3: before the cut-over),
 * in place of HappyView's reset-and-run-setup. Nothing changes until a new
 * mode is chosen, and the instance checks that one before it starts over,
 * so backing out or a refusal leaves the identity as it was. What's lost is
 * said plainly first, including what HappyView's own dialog leaves out (a
 * did:plc's DID and rotation key). `changed` reads the identity again,
 * after a change or a failure that may have changed it. Returns the opener.
 */
export function modeSheet(root: HTMLElement, { api }: CoreInstance, changed: () => void, signal: AbortSignal): (identity: ServiceIdentity | null) => void {
  const dialog = root.querySelector<HTMLDialogElement>("#si-mode")!;
  const $ = <E extends Element>(selector: string) => dialog.querySelector<E>(selector)!;
  const typedField = $<HTMLElement>("[data-slot=typed]");
  const typed = typedField.querySelector("input")!;
  const statusSlot = $<HTMLElement>("[data-slot=status]");
  const modesSlot = $<HTMLElement>("[data-slot=modes]");
  const hostsSlot = $<HTMLElement>("[data-slot=hosts]");
  const accountField = $<HTMLElement>("[data-slot=account]");
  const error = $<HTMLElement>("[data-slot=error]");
  const proceed = $<HTMLButtonElement>("[data-action=continue]");
  const back = $<HTMLButtonElement>("[data-action=back]");
  const change = $<HTMLButtonElement>("[data-action=change]");
  const typeahead = actorTypeahead(accountField.querySelector("[data-typeahead]")!, { onInput: () => sync() }, signal);
  const checks = hostChecks(api, () => draw(), signal);
  let identity: ServiceIdentity | null = null;
  let step: "confirm" | "choose" = "confirm";
  let mode: IdentityMode | null = null;
  let busy = false;
  // Which modes the instance allows (did:web only on its primary domain); everything until it says.
  let allowed: IdentitySetupStatus["allowed"];
  // Fail closed (MARVIN, Dec 3): without the instance's word on which modes it allows, nothing is changed.
  let statusRead = false;
  let statusFailure: unknown = null;
  // The domain a did:web would use, said up front (MARVIN, Dec 3): the instance builds it from its primary domain.
  let webHost: string | null = null;
  // hv#623 (Trezy, Dec 3: for launch): a did:web's domain is chosen from the instance's, each checked by it first,
  // where the instance's setup status carries `did_web` (detected, not by version: MARVIN, Dec 3).
  let didWeb: IdentitySetupStatus["didWeb"];
  let pickedHost: string | null = null;
  let round = 0;

  const current = () => (identity?.mode ?? "not_exposed") as IdentityMode;
  const chooses = () => didWeb !== undefined;
  const picking = () => chooses() && mode === "did_web";
  // Leaving a did:web with a chosen domain asks for the DID typed too (hv#623).
  const typedNeeded = () => needsTypedDid(current(), identity?.did, chooses(), didWeb?.chosen ?? null);
  // The current DID, typed: what the instance asks for before it lets a did:plc or an attachment go (confirm_did).
  const confirmed = () => !typedNeeded() || typed.value.trim() === identity?.did;

  const fail = (cause: unknown) => {
    redraw(error, cause ? errorWords(cause) : null);
    error.hidden = !cause;
  };

  const readStatus = () => {
    const mine = round;
    statusRead = false;
    statusFailure = null;
    draw();
    api.identitySetup.status().then(
      (status) => {
        if (signal.aborted || mine !== round) return;
        allowed = status.allowed;
        didWeb = status.didWeb;
        statusRead = true;
        draw();
      },
      (cause: unknown) => {
        if (signal.aborted || mine !== round) return;
        statusFailure = cause ?? new Error("Couldn't read which modes this instance allows.");
        draw();
      },
    );
  };

  function sync() {
    ariaDisabled(proceed, !confirmed());
    loading(change, busy);
    ariaDisabled(
      change,
      busy || !statusRead || !mode || mode === current() || (mode === "attach_account" && !typeahead.value().trim()) || (picking() && !pickedHost),
    );
    ariaDisabled(back, busy);
  }

  function draw() {
    const now = current();
    const did = identity?.did;
    for (const part of dialog.querySelectorAll<HTMLElement>("[data-step]")) part.hidden = part.dataset.step !== step;
    const loss = $<HTMLElement>("[data-slot=plc-loss]");
    loss.hidden = !(now === "did_plc" && did);
    if (!loss.hidden)
      redraw(loss, [
        h("strong", null, `${did} is deleted from this instance, with its rotation key.`),
        " The DID stays registered at the PLC directory, still listing this instance, and only the rotation key you downloaded can change it again.",
      ]);
    const attached = $<HTMLElement>("[data-slot=attached-note]");
    attached.hidden = !(now === "attach_account" && did);
    attached.textContent = `${did}'s DID document keeps listing this instance until you change the account's PLC entry yourself.`;
    typedField.hidden = !typedNeeded();
    typedField.querySelector("label")!.textContent = `Type ${did ?? ""} to continue`;

    redraw(statusSlot, modeStatus(statusRead, statusFailure, readStatus));
    redraw(
      modesSlot,
      modeChoices({
        current: now,
        chosen: mode,
        allowed,
        locked: !statusRead,
        webHost: chooses() ? null : webHost,
        onChoose: (next) => {
          mode = next;
          draw();
        },
      }),
    );
    if (picking() && didWeb) {
      // The usual domain is chosen once it's checked; the owner can pick another.
      pickedHost ??= firstUsable(didWeb.hosts, checks.get(), null);
      redraw(
        hostsSlot,
        hostPicker({
          hosts: didWeb.hosts,
          checks: checks.get(),
          value: pickedHost,
          onRetry: checks.retry,
          onChange: (next) => ((pickedHost = next), draw()),
        }),
      );
    } else redraw(hostsSlot, null);
    accountField.hidden = mode !== "attach_account";
    change.querySelector(".hv-button-body > span:last-child")!.textContent = mode === "not_exposed" ? "Stop exposing it" : "Change mode";
    sync();
  }

  let checking = false;
  const watchHosts = () => {
    const want = picking() && didWeb !== undefined && step === "choose";
    if (want && !checking) checks.run(didWeb!.hosts.map((x) => x.host));
    if (!want && checking) checks.stop();
    checking = want;
  };
  dialog.addEventListener("change", watchHosts, { signal });

  typed.addEventListener("input", sync, { signal });
  proceed.addEventListener(
    "click",
    () => {
      if (!confirmed()) return;
      step = "choose";
      draw();
      watchHosts();
      modesSlot.querySelector<HTMLInputElement>("input:checked:not(:disabled), input:not(:disabled)")?.focus();
    },
    { signal },
  );
  back.addEventListener(
    "click",
    () => {
      if (busy) return;
      step = "confirm";
      draw();
      watchHosts();
      proceed.focus();
    },
    { signal },
  );
  change.addEventListener(
    "click",
    () => {
      if (change.getAttribute("aria-disabled") === "true" || !mode) return;
      const chosen = mode;
      busy = true;
      dialog.setAttribute("aria-busy", "true");
      fail(null);
      sync();
      let done = false;
      void (async () => {
        try {
          // The account is checked both ways by the instance before anything changes.
          const attached = chosen === "attach_account" ? await confirmAccount(api, typeahead.value()) : undefined;
          // One step: the instance checks the mode first, so a refusal changes nothing (review, Dec 3).
          // Who changed it last is checked too: two admins at once get a 409, not a lost change.
          await api.identitySetup.changeMode(chosen, attached, {
            expectedMode: current(),
            confirmDid: typedNeeded() ? (identity?.did ?? undefined) : undefined,
            didWebHost: hostToSend(chosen, chooses(), pickedHost),
          });
          done = true;
          // Skipping needs no more steps.
          if (chosen === "not_exposed") await api.identitySetup.complete();
          if (signal.aborted) return;
          settle();
          dialog.close("confirm");
          changed();
        } catch (cause) {
          if (signal.aborted) return;
          settle();
          fail(cause ?? new Error("That didn't work. Try again."));
          // The mode changed before the failure, or someone else changed it meanwhile: the page shows where it really is.
          if (done || (cause instanceof AdminApiError && cause.code === "identity changed")) changed();
        }
      })();
    },
    { signal },
  );
  const settle = () => {
    busy = false;
    dialog.removeAttribute("aria-busy");
    sync();
  };
  dialog.addEventListener(
    "hv-dialog-close",
    () => {
      round += 1;
      checks.stop();
      checking = false;
      step = "confirm";
      mode = null;
      pickedHost = null;
      typed.value = "";
      typeahead.set("");
      fail(null);
    },
    { signal },
  );

  return (next) => {
    identity = next;
    round += 1;
    step = "confirm";
    mode = null;
    pickedHost = null;
    allowed = undefined;
    didWeb = undefined;
    webHost = null;
    typed.value = "";
    typeahead.set("");
    fail(null);
    const mine = round;
    api.listDomains().then(
      (domains) => {
        if (signal.aborted || mine !== round) return;
        const primary = domains.find((d) => d.primary);
        webHost = primary ? hostOfUrl(primary.url) : null;
        draw();
      },
      () => undefined,
    );
    readStatus();
    openDialog(dialog);
  };
}

/**
 * Choosing a mode fails closed: until the instance has said which modes it
 * allows, none can be chosen, and a failure to say so is shown with Try
 * again (MARVIN, Dec 3).
 */
export function modeStatus(read: boolean, failure: unknown, retry: () => void): Child {
  if (failure) return h("div", { class: "hv-stack" }, refusal(failure), h("div", { class: "hv-section-actions" }, button({ onclick: retry, "data-keep": "status-retry" }, "Try again")));
  return !read && h("p", { role: "status" }, "Checking which modes this instance allows…");
}

/** The modes to choose from: the current one, and any the instance doesn't allow, can't be chosen; a refused one says why. */
export function modeChoices({
  current,
  chosen,
  allowed,
  locked = false,
  webHost,
  onChoose,
}: {
  /** None on an instance that hasn't chosen one yet. */
  current: IdentityMode | null;
  chosen: IdentityMode | null;
  allowed?: IdentitySetupStatus["allowed"];
  /** Nothing can be chosen yet. */
  locked?: boolean;
  /** The host a did:web would name, when known: shown with the did:web choice. */
  webHost?: string | null;
  onChoose: (mode: IdentityMode) => void;
}): HTMLFieldSetElement {
  return h(
    "fieldset",
    { class: "hv-choice-set", disabled: locked },
    h("legend", { class: "hv-section-title" }, "mode"),
    MODES.map((m) => {
      const refused = allowed?.[m.value]?.ok === false;
      const id = `identity-mode-${m.value}`;
      return h(
        "div",
        { class: "hv-choice" },
        h("input", {
          type: "radio",
          id,
          name: "identity-mode",
          "aria-describedby": `${id}-about`,
          // The current mode shows selected (Trezy, Dec 3 round 4); choosing it again changes nothing.
          checked: (chosen ?? current) === m.value,
          disabled: refused,
          "data-keep": id,
          onchange: () => onChoose(m.value),
        }),
        h(
          "span",
          { class: "hv-choice-text" },
          h("label", { for: id, class: "hv-setting-label" }, m.label, m.value === current ? " (current)" : m.recommended && !refused ? " (recommended)" : ""),
          h(
            "span",
            { id: `${id}-about`, class: "hv-sub" },
            refused
              ? (allowed?.[m.value]?.reason ?? "Not available on this instance.")
              : m.value === "did_web" && webHost
                ? ["Its DID will be ", h("span", { class: "hv-mono hv-break" }, didWebFor(webHost)), ", from the primary domain. No keys to keep."]
                : m.description,
          ),
        ),
      );
    }),
  );
}
