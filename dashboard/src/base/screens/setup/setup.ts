import { confirmAccount } from "../../../core/data/actors";
import type { IdentityMode, IdentitySetupStatus } from "../../../core/data/api";
import type { ServiceIdentity, TelemetryMode, TelemetrySettings } from "../../../core/data/types";
import { settingRow } from "../../../core/dom/bits";
import { refusal } from "../../../core/dom/errors";
import { ariaDisabled, button, errorState, h, loading, redraw, skeleton } from "../../../core/dom/h";
import { corePaths } from "../../../core/routes";
import { hostOfUrl } from "../../../core/screens/identity/didWebChecks";
import { hostChecks, hostPicker } from "../../../core/screens/identity/hostPicker";
import { modeChoices as identityChoices, modeStatus } from "../../../core/screens/identity/modeSheet";
import { firstUsable, hostToSend, IDENTITY_MODES, needsTypedDid } from "../../../core/screens/identity/rules";
import { setupSection } from "../../../core/screens/identity/setupSection";
import { onInstance } from "../../../core/shell/instanceFrame";
import { actorTypeahead } from "../../../core/ui/typeahead";
import { setupDone } from "../../app/admission";
import { at } from "../../root";
import { navigate } from "../../router";
import { modeChoices as telemetryChoices } from "../telemetry/choices";
import { resumeAt, SETUP_STEPS, type SetupStep } from "./steps";

const template = (root: HTMLElement, name: string) => root.querySelector<HTMLTemplateElement>(`template[data-icon=${name}]`)!;

onInstance("[data-screen=setup]", (root, instance, signal) => {
  const { api } = instance;
  const page = root.closest<HTMLElement>("main")!;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const steps = $<HTMLOListElement>("[data-slot=steps]");
  const slot = $<HTMLElement>("[data-slot=step]");
  const identityPart = $<HTMLElement>("[data-part=identity]");
  const statusSlot = identityPart.querySelector<HTMLElement>("[data-slot=status]")!;
  const modesSlot = identityPart.querySelector<HTMLElement>("[data-slot=modes]")!;
  const hostsSlot = identityPart.querySelector<HTMLElement>("[data-slot=hosts]")!;
  const accountField = identityPart.querySelector<HTMLElement>("[data-slot=account]")!;
  const error = identityPart.querySelector<HTMLElement>("[data-slot=error]")!;
  const proceed = identityPart.querySelector<HTMLButtonElement>("[data-action=continue]")!;
  const typeahead = actorTypeahead(accountField.querySelector("[data-typeahead]")!, { onInput: () => drawIdentity() }, signal);
  const checks = hostChecks(api, () => drawIdentity(), signal);

  let step: SetupStep | null = null;
  let identity: ServiceIdentity | null = null;
  let status: IdentitySetupStatus | null = null;
  let statusFailure: unknown = null;
  let telemetry: TelemetrySettings | null = null;
  let chosen: IdentityMode | null = null;
  let pickedHost: string | null = null;
  let webHost: string | null = null;
  let busy = false;

  const current = (): IdentityMode | null => (identity ? (identity.mode as IdentityMode) : null);
  const chooses = () => status?.didWeb !== undefined;
  const picking = () => chooses() && chosen === "did_web";

  function go(next: SetupStep) {
    step = next;
    redraw(
      steps,
      SETUP_STEPS.map((s) => h("li", { "aria-current": s.key === next ? "step" : undefined }, s.label)),
    );
    identityPart.hidden = next !== "identity";
    checks.stop();
    if (next === "identity") {
      redraw(slot, null);
      readStatus();
    } else if (next === "finish") drawFinish();
    else if (next === "telemetry") drawTelemetry();
    else drawDone();
    (next === "identity" ? identityPart : slot).focus({ preventScroll: true });
  }

  // Identity: the mode, as Service Identity's mode sheet asks for it.

  function readStatus() {
    status = null;
    statusFailure = null;
    drawIdentity();
    api.identitySetup.status().then(
      (read) => {
        if (signal.aborted || step !== "identity") return;
        status = read;
        if (chooses()) checks.run(read.didWeb!.hosts.map((x) => x.host));
        drawIdentity();
      },
      (cause: unknown) => {
        if (signal.aborted || step !== "identity") return;
        statusFailure = cause ?? new Error("Couldn't read which modes this instance allows.");
        drawIdentity();
      },
    );
  }

  function drawIdentity() {
    if (step !== "identity") return;
    redraw(statusSlot, modeStatus(status !== null, statusFailure, readStatus));
    redraw(
      modesSlot,
      identityChoices({
        current: null,
        chosen,
        allowed: status?.allowed,
        locked: status === null || busy,
        webHost: chooses() ? null : webHost,
        onChoose: (next) => {
          chosen = next;
          drawIdentity();
        },
      }),
    );
    if (picking() && status?.didWeb) {
      pickedHost ??= firstUsable(status.didWeb.hosts, checks.get(), null);
      redraw(hostsSlot, hostPicker({ hosts: status.didWeb.hosts, checks: checks.get(), value: pickedHost, onRetry: checks.retry, onChange: (next) => ((pickedHost = next), drawIdentity()) }));
    } else redraw(hostsSlot, null);
    accountField.hidden = chosen !== "attach_account";
    loading(proceed, busy);
    ariaDisabled(proceed, busy || status === null || !chosen || (chosen === "attach_account" && !typeahead.value().trim()) || (picking() && !pickedHost));
  }

  const fail = (cause: unknown) => {
    redraw(error, cause ? refusal(cause) : null);
    error.hidden = !cause;
  };

  proceed.addEventListener(
    "click",
    () => {
      if (proceed.getAttribute("aria-disabled") === "true" || !chosen) return;
      const mode = chosen;
      busy = true;
      fail(null);
      drawIdentity();
      void (async () => {
        try {
          const attached = mode === "attach_account" ? await confirmAccount(api, typeahead.value()) : undefined;
          await api.identitySetup.changeMode(mode, attached, { expectedMode: current() ?? "not_exposed", didWebHost: hostToSend(mode, chooses(), pickedHost) });
          if (mode === "not_exposed") {
            await api.identitySetup.complete();
            setupDone();
          }
          identity = await api.getServiceIdentity();
          if (signal.aborted) return;
          busy = false;
          go(mode === "not_exposed" ? "telemetry" : "finish");
        } catch (cause) {
          if (signal.aborted) return;
          busy = false;
          fail(cause ?? new Error("That didn't work. Try again."));
          drawIdentity();
        }
      })();
    },
    { signal },
  );

  // Verify: the rest of the identity's setup, as Service Identity draws it.

  let finishing: AbortController | null = null;
  signal.addEventListener("abort", () => finishing?.abort(), { once: true });

  function drawFinish() {
    finishing?.abort();
    finishing = new AbortController();
    const own = finishing.signal;
    const section = h("div", { class: "hv-slot" });
    const reread = () =>
      api.getServiceIdentity().then(
        (next) => {
          if (own.aborted) return;
          identity = next;
          update(next, undefined);
          drawBack();
        },
        () => undefined,
      );
    const update = setupSection(
      section,
      {
        ...instance,
        root: page,
        icons: { plus: template(page, "plus"), check: template(page, "check"), alert: template(page, "alert"), close: template(page, "close") },
        done: () => {
          setupDone();
          go("telemetry");
        },
        changed: () => void reread(),
      },
      own,
    );
    const back = h("div", { class: "hv-section-actions" }, button({ variant: "ghost", onclick: () => go("identity") }, "Choose another mode"));
    // Leaving a DID that's been made asks for it typed (Service Identity's mode sheet), so it's changed from there.
    const drawBack = () => {
      back.hidden = !!identity && needsTypedDid(identity.mode as IdentityMode, identity.did, chooses(), status?.didWeb?.chosen ?? null);
    };
    redraw(slot, [identity && settingRow("Mode", [IDENTITY_MODES[identity.mode] ?? identity.mode]), section, back]);
    drawBack();
    update(identity, undefined);
  }

  // Telemetry: asked once; any answer, or a failure to save it, moves on.

  function drawTelemetry() {
    if (!telemetry) return go("done");
    if (telemetry.managed) {
      redraw(slot, [
        h("h2", { class: "hv-section-title" }, "daily reports are on"),
        h(
          "p",
          null,
          "This instance's hosting platform requires a daily report about how it's doing: how much data it holds, which features are used, and where it's struggling. It never includes records, handles, DIDs, contact details, or the contents of anything you've indexed. You can read the exact report under Settings › Telemetry.",
        ),
        h("div", { class: "hv-section-actions" }, button({ variant: "primary", onclick: () => go("done") }, "Continue")),
      ]);
      return;
    }
    let mode: TelemetryMode = "off";
    const save = button({ variant: "primary" }, "Continue");
    save.addEventListener(
      "click",
      () => {
        if (save.getAttribute("aria-busy") === "true") return;
        loading(save, true);
        // Declining is an answer too, so it's recorded: the dashboard's prompt asks only where nobody has answered.
        (mode === "off" ? api.telemetry.dismiss() : api.telemetry.update({ mode })).then(
          (next) => (telemetry = next),
          () => undefined,
        ).finally(() => !signal.aborted && go("done"));
      },
      { signal },
    );
    redraw(slot, [
      h("h2", { class: "hv-section-title" }, "help shape happyview"),
      h(
        "p",
        null,
        "HappyView can send its maintainers a daily report about how this instance is doing: how much data it holds, which features you use, and where it's struggling. It never includes records, handles, DIDs, or the contents of anything you've indexed. You can read the exact report, and change your mind, any time under Settings › Telemetry.",
      ),
      telemetryChoices("setup-telemetry", mode, false, (next) => (mode = next)),
      h("div", { class: "hv-section-actions" }, save),
    ]);
  }

  function drawDone() {
    const exposed = identity && identity.mode !== "not_exposed";
    redraw(slot, [
      h("h2", { class: "hv-section-title" }, "your appview is ready"),
      h(
        "p",
        null,
        exposed
          ? "Your service identity is set up, and your AppView is ready for requests from the AT Protocol network."
          : "HappyView is running with its own sign-in. You can set up a service identity any time under Integrations › Service Identity.",
      ),
      identity && settingRow("Service identity", [IDENTITY_MODES[identity.mode] ?? identity.mode], identity.did ? [identity.did] : undefined),
      h(
        "div",
        { class: "hv-section-actions" },
        button({ onclick: () => navigate(at(corePaths.newLexicon())) }, "Add a lexicon"),
        button({ variant: "primary", onclick: () => navigate(at(corePaths.lexicons())) }, "Open the dashboard"),
      ),
    ]);
  }

  const start = () => {
    redraw(slot, skeleton("Loading setup…", 4));
    Promise.all([
      api.identitySetup.status(),
      api.getServiceIdentity(),
      // Without settings:manage the question can't be asked here: it's skipped.
      api.telemetry.get().catch(() => null),
      api.listDomains().catch(() => []),
    ]).then(
      ([read, id, asked, domains]) => {
        if (signal.aborted) return;
        status = read;
        identity = id;
        telemetry = asked;
        const primary = domains.find((d) => d.primary);
        webHost = primary ? hostOfUrl(primary.url) : null;
        const step = resumeAt(read, asked);
        if (step === "home") return navigate(at(corePaths.lexicons()), { replace: true });
        go(step);
      },
      (cause: unknown) => {
        if (signal.aborted) return;
        redraw(slot, errorState("setup", cause instanceof Error ? cause.message : "Something went wrong.", start));
      },
    );
  };
  start();
  return () => checks.stop();
});
