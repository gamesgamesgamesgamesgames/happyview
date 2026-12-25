import { openDialog } from "@happyview/design-system/behaviors";
import { actorFor } from "../../data/actors";
import type { ServiceIdentity } from "../../data/types";
import { cloneFrom } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { refusal } from "../../dom/errors";
import { ariaDisabled, button, h, loading, redraw, type Child } from "../../dom/h";
import { host, policy } from "../../dom/host";
import { safeUrl } from "../../safeUrl";
import type { CoreInstance } from "../../shell/instance";
import { didWebChecks, didWebFor, finishable } from "./didWebChecks";
import { attachReturn, readPending, readWebSetup, withoutAttach, writePending, type WebSetupRead } from "./rules";

type Icons = {
  plus: HTMLTemplateElement;
  check: HTMLTemplateElement;
  alert: HTMLTemplateElement;
  close: HTMLTemplateElement;
};
type Context = CoreInstance & {
  root: HTMLElement;
  icons: Icons;
  addService?: () => void;
  done: () => void;
  changed: () => void;
};
type Step = { counted?: (count: number | undefined) => void };

const withIcon = (press: HTMLButtonElement, icon: HTMLTemplateElement) => {
  press.querySelector(".hv-button-body")!.prepend(cloneFrom(icon));
  return press;
};

const section = (...children: Child[]) =>
  h(
    "section",
    {
      class: "hv-section hv-notice",
      "aria-labelledby": "identity-setup-heading",
    },
    h("h2", { id: "identity-setup-heading", class: "hv-section-title" }, "finish setup"),
    children,
  );

/** A step's own press: busy while it runs, and what went wrong said after. */
function pressing(
  press: HTMLButtonElement,
  run: () => Promise<void>,
  failed: (cause: unknown) => void,
  signal: AbortSignal,
  fallback = "That didn't work. Try again.",
) {
  let busy = false;
  press.addEventListener(
    "click",
    () => {
      if (busy || press.getAttribute("aria-disabled") === "true") return;
      busy = true;
      loading(press, true);
      failed(null);
      run()
        .then(
          () => undefined,
          (cause: unknown) => !signal.aborted && failed(cause ?? new Error(fallback)),
        )
        .finally(() => {
          busy = false;
          if (!signal.aborted) loading(press, false);
        });
    },
    { signal },
  );
}

/** The last step of every mode. */
const finish = (ctx: Context) => async () => {
  await ctx.api.identitySetup.complete();
  ctx.done();
};

function notExposed(slot: HTMLElement, ctx: Context, signal: AbortSignal): Step {
  const failure = h("div");
  const press = button({ variant: "primary" }, "Finish without an identity");
  pressing(press, finish(ctx), (cause) => redraw(failure, refusal(cause)), signal);
  redraw(slot, section(h("p", null, "The instance isn't on the network as a service yet."), failure, h("div", { class: "hv-section-actions" }, press)));
  return {};
}

/** did:web: the document the instance serves, checked for what resolvers need before finishing (MARVIN, Dec 3). */
function webSetup(slot: HTMLElement, ctx: Context, identity: ServiceIdentity, signal: AbortSignal): Step {
  const viewer = ctx.root.querySelector<HTMLDialogElement>("#si-did-document")!;
  let read: WebSetupRead | undefined;
  let round = 0;
  let count: number | undefined;
  const failure = h("div");
  const finishing = button({ variant: "primary", "data-keep": "finish" }, "Finish setup");
  pressing(finishing, finish(ctx), (cause) => redraw(failure, refusal(cause)), signal);

  const load = () => {
    const mine = ++round;
    read = undefined;
    draw();
    void readWebSetup(ctx.api, identity.did).then((value) => {
      if (signal.aborted || mine !== round) return;
      read = value;
      draw();
    });
  };

  function draw() {
    const checks = read?.host && read.doc.ok ? didWebChecks(read.host, read.doc.value, read.reach) : null;
    const open = checks?.filter((c) => !c.ok) ?? [];
    const failing = open.length === 1 ? "1 check isn't" : `${open.length} checks aren't`;
    const can = read && finishable(checks, policy().httpsOnly);
    const label = can === "anyway" ? "Finish anyway" : "Finish setup";
    ariaDisabled(finishing, !can);
    finishing.querySelector(".hv-button-body > span:last-child")!.textContent = label;
    finishing.querySelector(".hv-button-body > svg")?.remove();
    // Finish says when a check isn't passing (Trezy, Dec 3 round 4), in its name as well as its icon.
    if (open.length) {
      withIcon(finishing, ctx.icons.alert);
      finishing.setAttribute("aria-label", `${label}. ${failing} passing: ${open.map((c) => c.label).join("; ")}.`);
      finishing.dataset.tooltip = `${failing} passing`;
    } else {
      finishing.removeAttribute("aria-label");
      delete finishing.dataset.tooltip;
    }
    const body: Child = !read
      ? h("p", { role: "status" }, "Checking the DID document…")
      : !read.host
        ? h("p", { class: "hv-field-error", role: "alert" }, "This instance has no primary domain for its did:web.")
        : !read.doc.ok
          ? [h("p", null, "The DID document couldn't be read."), refusal(read.doc.error)]
          : [
              h(
                "div",
                { class: "hv-checklist-head" },
                h("h3", { id: "did-document-checks", class: "hv-setting-label" }, "DID document"),
                h("span", { class: "hv-mono hv-break" }, didWebFor(read.host)),
                h(
                  "button",
                  {
                    type: "button",
                    class: "hv-link-button",
                    "aria-label": "View the DID document",
                    onclick: () => openDialog(viewer),
                  },
                  "View",
                ),
              ),
              h(
                "ul",
                {
                  class: "hv-checklist",
                  "aria-labelledby": "did-document-checks",
                },
                checks!.map((c) =>
                  h(
                    "li",
                    {
                      class: c.ok ? "hv-checklist-ok" : c.advisory ? "hv-checklist-warn" : "hv-checklist-failed",
                    },
                    cloneFrom(c.ok ? ctx.icons.check : c.advisory ? ctx.icons.alert : ctx.icons.close),
                    h(
                      "span",
                      { class: "hv-checklist-text" },
                      h("span", { class: "hv-visually-hidden" }, c.ok ? "Passed: " : c.advisory ? "Not yet: " : "Failed: "),
                      c.label,
                      !c.ok && h("span", { class: "hv-checklist-problem" }, c.problem),
                      c.key === "service" &&
                        !c.ok &&
                        ctx.addService &&
                        h("span", { class: "hv-checklist-action" }, withIcon(button({ onclick: ctx.addService }, "Add AppView service"), ctx.icons.plus)),
                    ),
                  ),
                ),
              ),
            ];
    if (read?.doc.ok) redraw(viewer.querySelector("[data-slot=code]")!, codeView(JSON.stringify(read.doc.value, null, 2), "DID document"));
    redraw(
      slot,
      section(
        body,
        failure,
        h("div", { class: "hv-section-actions" }, read && open.length > 0 && button({ onclick: load, "data-keep": "check-again" }, "Check again"), finishing),
      ),
    );
  }

  load();
  return {
    // Checked again when the page's services change (an AppView service added from here).
    counted: (next) => {
      if (next === count) return;
      const first = count === undefined;
      count = next;
      if (!first) load();
    },
  };
}

/**
 * did:plc: registered when asked (the genesis is public and can't be taken
 * back, so it waits for a click), and never twice: a DID already on the
 * identity goes straight to the key, and a failed register reads the
 * identity again in case it went through (HappyView refuses a second one
 * with 409). Then the rotation key, downloaded and confirmed stored, before
 * finishing, with HappyView's warnings.
 */
function plcSetup(slot: HTMLElement, ctx: Context, identity: ServiceIdentity, signal: AbortSignal): Step {
  const did = identity.did;
  if (!did) {
    const hint = h("div");
    const failure = h("div");
    const register = button({ variant: "primary" }, "Register the DID");
    let registering = false;
    register.addEventListener(
      "click",
      () => {
        if (registering) return;
        registering = true;
        loading(register, true);
        redraw(failure, null);
        ctx.api.identitySetup
          .registerPlc()
          .then(
            () => undefined,
            (cause: unknown) => !signal.aborted && redraw(failure, refusal(cause ?? new Error("The DID couldn't be registered."))),
          )
          .finally(() => {
            registering = false;
            if (!signal.aborted) loading(register, false);
            // Either way, the identity says whether there's a DID now.
            ctx.changed();
          });
      },
      { signal },
    );
    redraw(
      slot,
      section(
        h("p", null, "Register a new DID for this instance with the PLC directory. It's public, and can't be undone."),
        hint,
        failure,
        h("div", { class: "hv-section-actions" }, register),
      ),
    );
    return {
      // Services that exist at Register go into the DID (spaces-fix, Dec 3); offered while there are none.
      counted: (count) =>
        redraw(
          hint,
          count === 0 &&
            ctx.addService &&
            h(
              "div",
              { class: "hv-stack" },
              h("p", { class: "hv-sub" }, "Apps reach the instance through a service in its DID document. Services added before you register go into the DID."),
              h("div", { class: "hv-section-actions" }, withIcon(button({ onclick: ctx.addService }, "Add AppView service"), ctx.icons.plus)),
            ),
        ),
    };
  }

  let saved = false;
  const saveFailure = h("div");
  const failure = h("div");
  const download = button({ variant: "primary" }, "Download the rotation key");
  const stored = h("input", { type: "checkbox", disabled: true });
  const finishing = button({ variant: "primary" }, "Finish setup");
  const before = h("p", { class: "hv-sub" }, "Download the rotation key before finishing.");
  const sync = () => {
    stored.disabled = !saved;
    ariaDisabled(finishing, !saved || !stored.checked);
    before.hidden = saved;
  };
  stored.addEventListener("change", sync, { signal });
  pressing(
    download,
    async () => {
      const blob = await ctx.api.identitySetup.rotationKey();
      const url = URL.createObjectURL(blob);
      const link = h("a", { href: url, download: "rotation-key.bin" });
      document.body.append(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      saved = true;
      download.classList.replace("hv-button--primary", "hv-button--secondary");
      download.querySelector(".hv-button-body > span:last-child")!.textContent = "Download it again";
      sync();
    },
    (cause) => redraw(saveFailure, refusal(cause)),
    signal,
    "The key didn't download. Try again.",
  );
  pressing(finishing, finish(ctx), (cause) => redraw(failure, refusal(cause)), signal);
  sync();
  redraw(
    slot,
    section(
      h("p", null, "Registered as ", h("span", { class: "hv-mono hv-break" }, did), "."),
      h("p", null, "Download the rotation key now. You won't be able to get it again after this step."),
      h(
        "p",
        { class: "hv-notice hv-notice--danger", role: "note" },
        "If you lose this key and this HappyView instance goes down, you won't be able to recover or update your identity.",
      ),
      h("p", { class: "hv-sub" }, "Keep the file somewhere safe and offline: a password manager, an encrypted USB drive or a secure backup."),
      saveFailure,
      failure,
      h("div", { class: "hv-section-actions" }, download),
      // A browser can't tell a saved download from a cancelled one: the admin says so (review, Dec 3).
      h("label", { class: "hv-check" }, stored, h("span", null, "I've stored the rotation key somewhere safe.")),
      h("div", { class: "hv-section-actions" }, finishing),
      before,
    ),
  );
  return {};
}

/** The address to come back to from the sign-in. The instance checks its origin, so it's absolute. */
export const here = () => `${window.location.origin}${window.location.pathname}${window.location.search}`;

/**
 * Leave for the sign-in. Only an address on this dashboard's own origin
 * stays in the app (the fixtures answer one); anything else must be a safe
 * https address (review, Dec 3).
 */
function leaveFor(url: string) {
  const origin = window.location.origin;
  const parsed = new URL(url, origin);
  if (parsed.origin === origin) return host().navigate(`${parsed.pathname}${parsed.search}`);
  const target = safeUrl(url);
  if (!target) {
    writePending(null);
    throw new Error("The instance answered an address that isn't safe to open.");
  }
  window.location.assign(target);
}

/** Back from the sign-in: its state confirmed once by `confirm`, and taken out of the address. */
function returning(account: string, confirm: (state: string) => void, refused: (failure: Error) => void) {
  const query = new URLSearchParams(window.location.search);
  const back = attachReturn(query, account, readPending());
  if (!back) return;
  writePending(null);
  window.history.replaceState(window.history.state, "", withoutAttach(window.location.pathname, query));
  if ("failure" in back) refused(new Error(back.failure));
  else confirm(back.state);
}

/**
 * Attaching an account (HappyView's attach-auth and verify steps): sign in
 * as the account, which comes back here with a state the instance
 * confirms; then the account is emailed a code, which signs the PLC change
 * that lists this instance; then finish. A failed submit can still have
 * gone through, so the DID document can be checked instead.
 */
function attachSetup(slot: HTMLElement, ctx: Context, identity: ServiceIdentity, signal: AbortSignal): Step {
  const { api } = ctx;
  const account = identity.attachedAccountDid ?? "";
  let signedIn = false;
  let requested = false;
  let canCheck = false;
  let busy: string | null = null;
  let note: string | null = null;
  let failure: unknown = null;
  let handle: string | undefined;

  const who = h("span", { class: "hv-mono hv-break" }, account);
  const signIn = button({ variant: "primary", "data-keep": "sign-in" }, "Sign in as the account");
  const code = h("input", {
    id: "si-attach-code",
    class: "hv-input",
    autocomplete: "one-time-code",
    spellcheck: "false",
    "data-keep": "code",
  });
  const submit = button({ type: "submit", variant: "primary", "data-keep": "submit" }, "Submit the code");
  const resend = button({ "data-keep": "resend" }, "Send another code");
  const check = button({ "data-keep": "check" }, "Check the DID document");

  const say = (next: { busy?: string; failure?: unknown; note?: string }) => {
    busy = next.busy ?? null;
    failure = next.failure ?? null;
    note = next.note ?? null;
    draw();
  };
  // One step at a time: a submit and a check can't both finish setup (review, Dec 3).
  const run = async (what: string, action: () => Promise<void>) => {
    if (busy) return;
    say({ busy: what });
    try {
      await action();
    } catch (cause) {
      if (!signal.aborted) say({ failure: cause });
    }
  };
  const requestCode = () => {
    if (!signedIn || requested) return;
    requested = true;
    api.identitySetup.requestPlcToken().then(
      () => !signal.aborted && say({ note: "A code was emailed to the account's address." }),
      (cause: unknown) => !signal.aborted && say({ failure: cause }),
    );
  };

  signIn.addEventListener(
    "click",
    () =>
      void run("sign-in", async () => {
        const { url, state } = await api.identitySetup.attachSignIn(account, here());
        writePending({ did: account, at: Date.now(), state });
        leaveFor(url);
      }),
    { signal },
  );
  resend.addEventListener(
    "click",
    () => void run("resend", async () => (await api.identitySetup.requestPlcToken(), say({ note: "Another code was emailed." }))),
    { signal },
  );
  check.addEventListener(
    "click",
    () =>
      void run("check", async () => {
        if (!(await api.identitySetup.checkPlc())) throw new Error("The DID document doesn't list this instance yet. Submit the code again.");
        await api.identitySetup.complete();
        ctx.done();
      }),
    { signal },
  );
  code.addEventListener("input", () => sync(), { signal });
  const form = h("form", {
    class: "hv-stack",
    onsubmit: (event: Event) => {
      event.preventDefault();
      if (!code.value.trim()) return;
      void run("submit", async () => {
        try {
          await api.identitySetup.submitPlcToken(code.value.trim());
        } catch (cause) {
          // The PDS may have applied the change anyway (HappyView's setup-verify).
          canCheck = true;
          throw cause;
        }
        await api.identitySetup.complete();
        ctx.done();
      });
    },
  });

  function sync() {
    loading(signIn, busy === "sign-in" || busy === "confirm");
    for (const [what, press] of [
      ["submit", submit],
      ["resend", resend],
      ["check", check],
    ] as const) {
      loading(press, busy === what);
      ariaDisabled(press, busy !== null || (press === submit && !code.value.trim()));
    }
  }

  function draw() {
    sync();
    if (!signedIn) {
      who.textContent = handle ? `@${handle}` : account;
      redraw(
        slot,
        section(
          h(
            "p",
            null,
            "Sign in as ",
            who,
            " to let this instance change its DID document. You'll leave this page briefly to sign in on the account's data server, then come back here. The sign-in lasts 10 minutes.",
          ),
          refusal(failure),
          h("div", { class: "hv-section-actions" }, signIn),
        ),
      );
      return;
    }
    redraw(form, [
      h("p", null, "Enter the code the account was emailed. It signs the change that lists this instance in the account's DID document."),
      note && h("p", { role: "status" }, note),
      h("div", { class: "hv-field" }, h("label", { for: "si-attach-code", class: "hv-field-label" }, "Code"), code),
      canCheck &&
        h(
          "p",
          { class: "hv-sub" },
          "The data server may have applied the change anyway. If the account's DID document now lists this instance, setup can finish.",
        ),
      refusal(failure),
      h("div", { class: "hv-section-actions" }, submit, resend, canCheck && check),
    ]);
    if (!slot.contains(form)) redraw(slot, section(form));
  }

  if (account) {
    void actorFor(api, account).then((actor) => {
      if (signal.aborted || !actor.handle) return;
      handle = actor.handle;
      draw();
    });
  }
  // Where it was, after a reload: signed in already, and the code already sent (review, Dec 3).
  api.identitySetup.status().then(
    (status) => {
      if (signal.aborted || !status.attach) return;
      if (status.attach.codeRequested) {
        requested = true;
        say({
          note: "A code was emailed to the account's address. Send another if it hasn't arrived.",
        });
      }
      if (status.attach.signedIn && !signedIn) {
        signedIn = true;
        draw();
        requestCode();
      }
    },
    () => {},
  );
  returning(
    account,
    (state) => {
      say({ busy: "confirm" });
      api.identitySetup.attachConfirm(state).then(
        () => {
          if (signal.aborted) return;
          signedIn = true;
          say({});
          requestCode();
        },
        (cause: unknown) => !signal.aborted && say({ failure: cause }),
      );
    },
    (cause) => say({ failure: cause }),
  );
  draw();
  return {};
}

/**
 * Signing in as the attached account again, when its session has expired
 * (HappyView answers "Your PDS session has expired or been revoked"). Its
 * return is confirmed like setup's.
 */
function reauthenticate(slot: HTMLElement, ctx: Context, identity: ServiceIdentity, signal: AbortSignal): Step {
  const account = identity.attachedAccountDid ?? identity.did ?? "";
  const status = h("div");
  const signIn = button({}, "Sign in again");
  const say = (next: { failure?: unknown; note?: string }) => redraw(status, [next.note && h("p", { role: "status" }, next.note), refusal(next.failure)]);
  pressing(
    signIn,
    async () => {
      const { url, state } = await ctx.api.identitySetup.attachSignIn(account, here(), { reauth: true });
      writePending({ did: account, at: Date.now(), state });
      leaveFor(url);
    },
    (cause) => say({ failure: cause }),
    signal,
  );
  redraw(
    slot,
    h(
      "section",
      { class: "hv-section", "aria-labelledby": "identity-reauth-heading" },
      h("h2", { id: "identity-reauth-heading", class: "hv-section-title" }, "account sign-in"),
      h(
        "p",
        { class: "hv-sub" },
        "If the instance can no longer reach the attached account's data server (its session expired or was revoked), sign in as it again.",
      ),
      status,
      h("div", { class: "hv-section-actions" }, signIn),
    ),
  );
  returning(
    account,
    (state) =>
      ctx.api.identitySetup.attachConfirm(state).then(
        () =>
          !signal.aborted &&
          say({
            note: "Signed in again. The instance can reach the account's data server.",
          }),
        (cause: unknown) => !signal.aborted && say({ failure: cause }),
      ),
    (cause) => say({ failure: cause }),
  );
  return {};
}

/**
 * The rest of an identity change, after the mode is chosen (HappyView's
 * setup verify step, setup-verify.tsx), while setup isn't finished. Drawn
 * again only when the identity changes; `update` passes the services'
 * count, which setup offers the AppView service on.
 */
export function setupSection(
  slot: HTMLElement,
  ctx: Context,
  signal: AbortSignal,
): (identity: ServiceIdentity | null, serviceCount: number | undefined) => void {
  let key: string | null = null;
  let controller: AbortController | null = null;
  let step: Step = {};
  signal.addEventListener("abort", () => controller?.abort(), { once: true });
  return (identity, serviceCount) => {
    const next = identity ? [identity.mode, identity.did, identity.attachedAccountDid, identity.setupComplete].join("|") : null;
    if (next !== key) {
      key = next;
      controller?.abort();
      controller = new AbortController();
      step = {};
      redraw(slot, null);
      if (identity) {
        const own = controller.signal;
        if (identity.setupComplete) {
          if (identity.mode === "attach_account") step = reauthenticate(slot, ctx, identity, own);
        } else if (identity.mode === "did_web") step = webSetup(slot, ctx, identity, own);
        else if (identity.mode === "did_plc") step = plcSetup(slot, ctx, identity, own);
        else if (identity.mode === "attach_account") step = attachSetup(slot, ctx, identity, own);
        else if (identity.mode === "not_exposed") step = notExposed(slot, ctx, own);
      }
    }
    step.counted?.(serviceCount);
  };
}
