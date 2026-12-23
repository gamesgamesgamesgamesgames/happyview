import { openDialog } from "@happyview/design-system/behaviors";
import { AdminApiError, SPACE_IDENTITY_UNAVAILABLE } from "../../data/api";
import type { Space, SpaceHandoff } from "../../data/types";
import { confirming } from "../../dom/confirm";
import { button, h, redraw } from "../../dom/h";
import { resource, staleNotice, viewState } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { resolveViewer } from "../team/viewer";
import { confirmer } from "./confirmer";
import { didCheck } from "./didCheck";
import { HOSTING_LABELS, hostingActions, SIMPLE, type HostingAction, type Simple } from "./hosting";
import { takeDraft, type SpaceIdentityDraft } from "./spaceIdentity";
import { hostingView } from "./views";

type Kept<K extends SpaceIdentityDraft["kind"]> = Extract<SpaceIdentityDraft, { kind: K }>;

/**
 * Where a space is hosted, and its moves to another PDS: a space-DID
 * hand-off an admin starts, or a creator's move to their own PDS. Each
 * action asks for the DID back; one kept through a sign-in opens again.
 */
export function hostingPanel(panel: HTMLElement, root: HTMLElement, { api, viewerDid }: CoreInstance, space: Space, name: (did: string) => Node, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const writable = api.capabilities.spaceIdentity;
  const confirmed = confirmer(api, space.id);
  const hosting = resource(() => api.getSpaceHandoff(space.id), draw, signal);
  const identity = resource(() => api.getSpaceIdentity(space.id), draw, signal);
  const team = resource(() => api.listTeam(), draw, signal);
  let did: string | null = null;
  let handoff: SpaceHandoff | null = null;
  let restored = false;

  const starting = $<HTMLDialogElement>("#space-handoff");
  const startDid = didCheck(starting, signal);
  const pds = $<HTMLInputElement>("#space-handoff-pds");
  const invite = $<HTMLInputElement>("#space-handoff-invite");
  const members = starting.querySelector<HTMLInputElement>("[data-check=members]")!;
  const published = starting.querySelector<HTMLInputElement>("[data-check=published]")!;
  const askStart = (opener: Element | null, kept?: Kept<"handoff">) => {
    if (!did) return;
    pds.value = kept?.targetPds ?? "";
    invite.value = "";
    members.checked = kept?.confirmNewMembersNeedSpacesPds ?? false;
    published.checked = kept?.confirmDropPublishedMembers ?? false;
    startDid.ask(did, kept?.confirmDid);
    openDialog(starting, opener);
  };
  confirming(
    starting,
    async () => {
      const kept: Kept<"handoff"> = {
        kind: "handoff",
        targetPds: pds.value,
        confirmDid: startDid.input.value,
        confirmNewMembersNeedSpacesPds: members.checked,
        confirmDropPublishedMembers: published.checked,
      };
      await confirmed(kept, () => api.spaceIdentity.startHandoff(space.id, { ...kept, targetPds: kept.targetPds.trim(), inviteCode: invite.value.trim() || undefined }));
      hosting.reload();
    },
    { ready: () => pds.value.trim() !== "" && members.checked && startDid.input.value === did },
    signal,
  );

  const simple = $<HTMLDialogElement>("#space-simple");
  const simpleDid = didCheck(simple, signal);
  const simpleConfirm = simple.querySelector<HTMLButtonElement>("[data-confirm]")!;
  let asked: Simple = "handoff-cancel";
  const askSimple = (kind: Simple, opener: Element | null, confirmDid?: string) => {
    if (!did) return;
    asked = kind;
    const { title, body, confirmLabel } = SIMPLE[kind];
    simple.querySelector(".hv-dialog-title")!.textContent = title;
    simple.querySelector("[data-slot=body]")!.textContent = body;
    simpleConfirm.querySelector(".hv-button-body > span:last-child")!.textContent = confirmLabel;
    simpleDid.ask(did, confirmDid);
    openDialog(simple, opener);
  };
  confirming(
    simple,
    async () => {
      const kind = asked;
      const confirmDid = simpleDid.input.value;
      const act = {
        "handoff-cancel": () => api.spaceIdentity.cancelHandoff(space.id, handoff!.id, confirmDid),
        undelegate: () => api.spaceIdentity.undelegate(space.id, confirmDid),
        "move-cancel": () => api.spaceIdentity.cancelMove(space.id, confirmDid),
        "move-finish": () => api.spaceIdentity.finishMove(space.id, confirmDid),
        "move-abandon": () => api.spaceIdentity.abandonMove(space.id, confirmDid),
      }[kind];
      await confirmed({ kind, confirmDid }, act, kind === "handoff-cancel" ? handoff!.id : space.id);
      hosting.reload();
    },
    { ready: () => simpleDid.input.value === did },
    signal,
  );

  const releasing = $<HTMLDialogElement>("#space-release");
  const releaseDid = didCheck(releasing, signal);
  const checkedField = releasing.querySelector<HTMLElement>("[data-slot=checked]")!;
  const checked = checkedField.querySelector("textarea")!;
  const askRelease = (opener: Element | null, kept?: Kept<"move-release">) => {
    if (!did) return;
    releaseDid.ask(did, kept?.confirmDid);
    checked.value = kept?.checked ?? "";
    checkedField.hidden = !kept?.checked;
    openDialog(releasing, opener);
  };
  confirming(
    releasing,
    async () => {
      const confirmDid = releaseDid.input.value;
      const note = checked.value.trim();
      try {
        await confirmed({ kind: "move-release", confirmDid, checked: note }, () => api.spaceIdentity.releaseMove(space.id, confirmDid, note || undefined));
      } catch (cause) {
        // The creator's PDS may still hold a copy: say what was checked, and try again.
        if (cause instanceof AdminApiError && cause.code === "CopyRemains") checkedField.hidden = false;
        throw cause;
      }
      hosting.reload();
    },
    { ready: () => releaseDid.input.value === did && (checkedField.hidden || checked.value.trim() !== "") },
    signal,
  );
  releasing.addEventListener("hv-dialog-close", () => ((checked.value = ""), (checkedField.hidden = true)), { signal });

  const ask = (action: HostingAction, opener: Element) => {
    if (action === "handoff") askStart(opener);
    else if (action === "move-release") askRelease(opener);
    else askSimple(action, opener);
  };

  function draw(): void {
    const state = hosting.get();
    const waiting = viewState(state, "this space's hosting", hosting.reload);
    if (waiting) return redraw(panel, waiting);
    if (state.status !== "ready") return;
    const known = identity.get();
    did = known.status === "ready" ? known.data.did : null;
    handoff = state.data.handoff;
    const actions = hostingActions(state.data.hosting, handoff);
    const viewer = resolveViewer(team.get(), viewerDid);
    redraw(panel, [
      staleNotice(state, hosting.reload),
      writable &&
        viewer.holds("spaces:manage-identity") &&
        did &&
        actions.length > 0 &&
        h(
          "div",
          { class: "hv-toolbar" },
          h(
            "div",
            { class: "hv-toolbar-end" },
            actions.map((action) =>
              button(
                {
                  variant: action === "handoff" ? "primary" : action === "move-release" || action === "move-finish" ? "secondary" : "danger",
                  "data-keep": `hosting-${action}`,
                  onclick: (event) => ask(action, event.currentTarget as HTMLElement),
                },
                HOSTING_LABELS[action],
              ),
            ),
          ),
        ),
      !writable && h("p", { class: "hv-notice", role: "note" }, SPACE_IDENTITY_UNAVAILABLE),
      handoff?.state === "active" && handoff.move?.heldAt && h("p", { class: "hv-notice", role: "status" }, "This move is held: a repo for this space is already on the creator's PDS."),
      hostingView(state.data.hosting, handoff, name),
    ]);
    if (restored || !did) return;
    restored = true;
    // Only what can still be done: a hand-off since finished has nothing to cancel.
    const kept = takeDraft(space.id, actions);
    if (kept?.kind === "handoff") askStart(null, kept);
    else if (kept?.kind === "move-release") askRelease(null, kept);
    else if (kept) askSimple(kept.kind, null, kept.confirmDid);
  }
  draw();
}
