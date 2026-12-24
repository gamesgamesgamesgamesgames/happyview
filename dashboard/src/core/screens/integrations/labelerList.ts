import { openDialog } from "@happyview/design-system/behaviors";
import { confirmAccount } from "../../data/actors";
import type { Labeler } from "../../data/types";
import { badge, cloneFrom, stacked } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { button, fact, h, loading, redraw } from "../../dom/h";
import { pending, resource } from "../../dom/resource";
import { onInstance } from "../../shell/instanceFrame";
import { memberNames } from "../../ui/memberName";
import { actorTypeahead } from "../../ui/typeahead";
import { focusToolbar } from "../toolbar";

/**
 * Integrations › Labelers: the labelers this instance takes labels from,
 * by handle where the instance resolves one, with add, pause or resume, and
 * remove. Pausing is a PATCH, so it shows
 * only where the instance's release allows it.
 */
onInstance("[data-screen=labelers]", (root, { api }, signal) => {
  const nameOf = memberNames(api, signal);
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const add = $<HTMLButtonElement>("[data-action=add]");
  const failure = $<HTMLElement>("[data-slot=failure]");
  const slot = $<HTMLElement>("[data-slot=list]");
  const adding = $<HTMLDialogElement>("#labeler-add");
  const removing = $<HTMLDialogElement>("#labeler-remove");
  const check = adding.querySelector<HTMLElement>("[data-slot=check]")!;
  let target: string | null = null;
  // A pause or resume in flight: its button stays loading until the reloaded
  // list shows the new state, or the reread fails, or 15 seconds pass.
  let held: { did: string; paused: boolean; failures: number; timer: ReturnType<typeof setTimeout> } | null = null;

  const list = resource(() => api.listLabelers(), () => draw(), signal);
  signal.addEventListener("abort", () => clearTimeout(held?.timer));

  const settle = () => {
    if (!held) return;
    clearTimeout(held.timer);
    held = null;
  };

  const setPaused = async (did: string, paused: boolean) => {
    if (held) return;
    const state = list.get();
    held = { did, paused, failures: state.status === "loading" ? 0 : state.failures, timer: setTimeout(() => (settle(), draw()), 15_000) };
    failure.hidden = true;
    draw();
    try {
      await api.setLabelerPaused(did, paused);
      list.reload();
    } catch (cause) {
      settle();
      failure.textContent = cause instanceof Error ? cause.message : "That didn't work. Try again.";
      failure.hidden = false;
      draw();
    }
  };

  const row = (labeler: Labeler) => {
    const paused = labeler.status !== "active";
    const name = labeler.handle ?? labeler.did;
    const toggle =
      api.capabilities.patchRequests &&
      button(
        { "aria-label": `${paused ? "Resume" : "Pause"} ${name}`, "data-keep": `pause-${labeler.did}`, "data-needs": "labelers:create", onclick: () => void setPaused(labeler.did, !paused) },
        paused ? "Resume" : "Pause",
      );
    if (toggle) {
      if (held?.did === labeler.did) loading(toggle, true);
      else if (held) toggle.disabled = true;
    }
    let remove: HTMLButtonElement | null = null;
    if (!labeler.declared) {
      remove = cloneFrom<HTMLButtonElement>($("template[data-remove]"));
      remove.setAttribute("aria-label", `Remove ${name}`);
      remove.dataset.tooltip = `Remove ${name}`;
      remove.dataset.keep = `remove-${labeler.did}`;
      remove.dataset.needs = "labelers:delete";
      remove.addEventListener("click", () => {
        target = labeler.did;
        openDialog(removing, remove);
      });
    }
    return h(
      "li",
      null,
      h(
        "article",
        { class: "hv-row", "data-muted": paused ? "true" : undefined },
        h(
          "div",
          { class: "hv-row-main" },
          h(
            "div",
            { class: "hv-row-head" },
            h("h2", { class: "hv-row-title" }, labeler.handle ? `@${labeler.handle}` : nameOf(labeler.did)),
            h("span", { class: "hv-inline" }, badge(labeler.status, paused ? "warning" : "success"), labeler.declared && badge("happyview.toml")),
          ),
          h(
            "dl",
            { class: "hv-facts" },
            fact("did", labeler.did),
            fact("cursor", labeler.cursor ?? h("span", { class: "hv-muted" }, "none yet")),
            fact("subscribed at", stacked(labeler.createdAt)),
            fact("updated at", stacked(labeler.updatedAt)),
          ),
          h("div", { class: "hv-row-foot" }, toggle, remove),
        ),
      ),
    );
  };

  const draw = () => {
    const state = list.get();
    if (held && state.status !== "loading") {
      const now = state.status === "ready" ? state.data.find((l) => l.did === held!.did) : undefined;
      if ((state.status === "ready" && (!now || (now.status !== "active") === held.paused)) || state.failures !== held.failures) settle();
    }
    add.hidden = state.status === "error";
    redraw(
      slot,
      pending(state, "labelers", list.reload) ??
        (state.status === "ready" && state.data.length === 0
          ? h("div", { class: "hv-state hv-state--empty" }, h("h2", { class: "hv-state-title" }, "No labelers yet"))
          : state.status === "ready" && h("ul", { class: "hv-rows", "data-wide": "grid", "aria-label": "Labelers" }, state.data.map(row))),
    );
  };

  // A handle is resolved as it's typed, and checked both ways, so its DID is
  // on screen before anything is subscribed.
  let resolved: { input: string; did: string } | null = null;
  let lookup: { input: string; error: string } | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  signal.addEventListener("abort", () => clearTimeout(timer));
  let asking = 0;
  const typed = () => typeahead.value().trim();
  const checkable = (value: string) => Boolean(value) && (value.startsWith("did:") || value.includes("."));
  const say = () => {
    const value = typed();
    const checking = checkable(value) && resolved?.input !== value && lookup?.input !== value;
    check.className = resolved?.input === value || lookup?.input === value || checking ? "hv-notice" : "hv-visually-hidden";
    check.replaceChildren(
      ...(resolved?.input === value
        ? resolved.input.startsWith("did:")
          ? [h("span", { class: "hv-mono hv-break" }, resolved.did), " resolves."]
          : ["Confirmed: ", h("span", { class: "hv-mono hv-break" }, resolved.did), "."]
        : lookup?.input === value
          ? [lookup.error, " ", h("button", { type: "button", class: "hv-link-button", onclick: () => ((lookup = null), lookUp()) }, "Check again")]
          : checking
            ? ["Checking…"]
            : []),
    );
    adding.dispatchEvent(new Event("input"));
  };
  const lookUp = () => {
    clearTimeout(timer);
    const value = typed();
    const mine = ++asking;
    say();
    if (!checkable(value)) return;
    timer = setTimeout(() => {
      confirmAccount(api, value).then(
        (did) => mine === asking && !signal.aborted && ((resolved = { input: value, did }), say()),
        (cause: unknown) => mine === asking && !signal.aborted && ((lookup = { input: value, error: cause instanceof Error ? cause.message : "That handle didn't resolve." }), say()),
      );
    }, 400);
  };
  const typeahead = actorTypeahead(
    adding.querySelector<HTMLElement>("[data-typeahead]")!,
    {
      onInput: () => {
        resolved = null;
        lookup = null;
        lookUp();
      },
    },
    signal,
  );
  signal.addEventListener("abort", () => {
    clearTimeout(timer);
    settle();
  });

  add.addEventListener("click", () => openDialog(adding, add), { signal });
  adding.addEventListener(
    "hv-dialog-close",
    () => {
      typeahead.set("");
      resolved = null;
      lookup = null;
      asking += 1;
      say();
    },
    { signal },
  );
  confirming(
    adding,
    async () => {
      if (!resolved || resolved.input !== typed()) throw new Error("Wait for the account to be checked.");
      await api.addLabeler(resolved.did);
      resolved = null;
      list.reload();
    },
    { ready: () => resolved !== null && resolved.input === typed() },
    signal,
  );
  confirming(
    removing,
    async () => {
      if (!target) return;
      await api.removeLabeler(target);
      list.reload();
    },
    { after: focusToolbar },
    signal,
  );
  draw();
});
