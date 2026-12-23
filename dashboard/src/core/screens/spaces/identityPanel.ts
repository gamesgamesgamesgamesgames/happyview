import { openDialog } from "@happyview/design-system/behaviors";
import { SPACE_IDENTITY_UNAVAILABLE } from "../../data/api";
import type { ExportedRotationKey, Space, SpaceIdentity, SpaceIdentityChange } from "../../data/types";
import { confirming } from "../../dom/confirm";
import { fieldMessage } from "../../dom/controls";
import { copyButton } from "../../dom/copy";
import { errorWords } from "../../dom/errors";
import { fact, h, loading, redraw } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { resource, staleNotice, viewState } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { resolveViewer } from "../team/viewer";
import { confirmer } from "./confirmer";
import { didCheck } from "./didCheck";
import { describeChange, documentOf, IDENTITY_ACTIONS, keyPositions, parseChanges, takeDraft, type SpaceIdentityDraft } from "./spaceIdentity";
import { changeLines, identityView } from "./views";

type Kept<K extends SpaceIdentityDraft["kind"]> = Extract<SpaceIdentityDraft, { kind: K }>;

/**
 * A space's DID: its rotation keys, document and the operations the
 * instance signed. Each action is a dialog that asks for the DID back; one
 * kept through a sign-in opens again with what was typed.
 */
export function identityPanel(panel: HTMLElement, root: HTMLElement, { api, viewerDid }: CoreInstance, space: Space, name: (did: string) => Node, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const copy = $<HTMLTemplateElement>("template[data-copy]");
  const keyIcon = $<HTMLTemplateElement>("template[data-key-icon]");
  const writable = api.capabilities.spaceIdentity;
  const confirmed = confirmer(api, space.id);
  const identity = resource(() => api.getSpaceIdentity(space.id), draw, signal);
  const team = resource(() => api.listTeam(), draw, signal);
  let current: SpaceIdentity | null = null;
  let restored = false;

  const addKey = $<HTMLDialogElement>("#space-add-key");
  const keyInput = $<HTMLInputElement>("#space-key");
  const addDid = didCheck(addKey, signal);
  let position = 0;
  const askAddKey = (opener: Element | null, kept?: Kept<"rotation-keys">) => {
    if (!current) return;
    keyInput.value = kept?.key ?? "";
    position = kept?.position ?? 0;
    addDid.ask(current.did, kept?.confirmDid);
    redraw(
      addKey.querySelector("[data-slot=position]")!,
      choiceMenu({
        id: "space-position",
        labelledby: "space-position-label",
        options: keyPositions(current.rotationKeys.length),
        value: String(position),
        onSelect: (value) => (position = Number(value)),
      }),
    );
    openDialog(addKey, opener);
  };
  confirming(
    addKey,
    async () => {
      const input = { key: keyInput.value.trim(), position, confirmDid: addDid.input.value };
      const done = await confirmed({ kind: "rotation-keys", ...input }, () => api.spaceIdentity.addRotationKey(space.id, input));
      if (done) identity.reload();
    },
    { ready: () => keyInput.value.trim() !== "" && addDid.input.value === current?.did },
    signal,
  );

  const exporting = $<HTMLDialogElement>("#space-export");
  const exportDid = didCheck(exporting, signal);
  const exported = $<HTMLDialogElement>("#space-exported");
  let shown: ExportedRotationKey | null = null;
  const askExport = (opener: Element | null, kept?: Kept<"export">) => {
    if (!current) return;
    exportDid.ask(current.did, kept?.confirmDid);
    openDialog(exporting, opener);
  };
  confirming(
    exporting,
    async () => {
      const confirmDid = exportDid.input.value;
      const key = await confirmed({ kind: "export", confirmDid }, () => api.spaceIdentity.exportRotationKey(space.id, confirmDid));
      if (key) shown = key;
    },
    { ready: () => exportDid.input.value === current?.did },
    signal,
  );
  exporting.addEventListener(
    "hv-dialog-close",
    () => {
      if (!shown) return;
      redraw(
        exported.querySelector("[data-slot=key]")!,
        h(
          "dl",
          { class: "hv-facts" },
          fact("key type", shown.keyType),
          fact("public key", h("span", { class: "hv-mono hv-break" }, shown.publicKey), true),
          fact("private key", [h("span", { class: "hv-mono hv-break" }, shown.privateKeyMultibase), " ", copyButton(copy, shown.privateKeyMultibase, "Copy private key")], true),
        ),
      );
      shown = null;
      openDialog(exported, panel.querySelector("[data-action=export]"));
    },
    { signal },
  );
  exported.addEventListener("hv-dialog-close", () => redraw(exported.querySelector("[data-slot=key]")!, null), { signal });

  const sheet = operationSheet(root, api, space, () => current, () => identity.reload(), confirmed, signal);

  const action = (key: string, label: string, onclick: (event: Event) => void, variant = "secondary", icon = false) =>
    h(
      "button",
      { type: "button", class: `hv-button hv-button--${variant}`, "data-action": key, onclick },
      h("span", { class: "hv-button-body" }, icon && keyIcon.content.firstElementChild!.cloneNode(true), h("span", null, label)),
    );

  function draw(): void {
    const state = identity.get();
    const waiting = viewState(state, "this space's identity", identity.reload);
    if (waiting) return redraw(panel, waiting);
    if (state.status !== "ready") return;
    current = state.data;
    sheet.update();
    const viewer = resolveViewer(team.get(), viewerDid);
    const opener = (event: Event) => event.currentTarget as HTMLElement;
    redraw(panel, [
      staleNotice(state, identity.reload),
      writable &&
        viewer.holds("spaces:manage-identity") &&
        h(
          "div",
          { class: "hv-toolbar" },
          h(
            "div",
            { class: "hv-toolbar-end" },
            action("add-key", "Add rotation key", (event) => askAddKey(opener(event)), "secondary", true),
            action("operations", "Change DID document", (event) => sheet.open(opener(event))),
            viewer.all && current.happyviewCanSign && action("export", "Export rotation key", (event) => askExport(opener(event)), "danger"),
          ),
        ),
      !writable && h("p", { class: "hv-notice", role: "note" }, SPACE_IDENTITY_UNAVAILABLE),
      identityView(current, name, copy),
    ]);
    if (restored) return;
    restored = true;
    const kept = takeDraft(space.id, IDENTITY_ACTIONS);
    if (kept?.kind === "rotation-keys") askAddKey(null, kept);
    else if (kept?.kind === "export") askExport(null, kept);
    else if (kept?.kind === "operations") sheet.open(null, kept);
  }
  draw();
}

/** Change the DID document: the operation as JSON, previewed by the instance, then signed and submitted. */
function operationSheet(
  root: HTMLElement,
  api: CoreInstance["api"],
  space: Space,
  identity: () => SpaceIdentity | null,
  reload: () => void,
  confirmed: ReturnType<typeof confirmer>,
  signal: AbortSignal,
): { open(opener: Element | null, kept?: Kept<"operations">): void; update(): void } {
  const sheet = root.querySelector<HTMLDialogElement>("#space-operation")!;
  const $ = <E extends Element>(selector: string) => sheet.querySelector<E>(selector)!;
  const text = $<HTMLTextAreaElement>("textarea");
  const field = $<HTMLElement>("[data-field=operation]");
  const section = $<HTMLElement>("[data-slot=preview]");
  const relinquish = $<HTMLLabelElement>("[data-slot=relinquish]");
  const acknowledge = $<HTMLLabelElement>("[data-slot=acknowledge]");
  const relinquishBox = relinquish.querySelector("input")!;
  const acknowledgeBox = acknowledge.querySelector("input")!;
  const failureLine = $<HTMLElement>("[data-slot=failure]");
  const did = didCheck(sheet, signal);
  const close = $<HTMLButtonElement>(".hv-sheet-head [data-hv-close]");
  const cancel = $<HTMLButtonElement>("[data-action=cancel]");
  const previewButton = $<HTMLButtonElement>("[data-action=preview]");
  const submit = $<HTMLButtonElement>("[data-action=submit]");
  let preview: { text: string; change: SpaceIdentityChange } | null = null;
  // What the preview section shows; undefined until it's drawn for this opening.
  let shownChange: SpaceIdentityChange | null | undefined;
  let busy: "preview" | "submit" | null = null;
  let failure: unknown = null;
  let head: string | null = null;

  const start = () => {
    const now = identity();
    return now ? JSON.stringify(documentOf(now), null, 2) : "";
  };
  const reset = () => {
    text.value = start();
    did.input.value = "";
    relinquishBox.checked = false;
    acknowledgeBox.checked = false;
    preview = null;
    failure = null;
  };

  function sync(): void {
    const now = identity();
    const result = parseChanges(text.value);
    const problem = "error" in result ? result.error : null;
    fieldMessage(field, { error: problem, helper: "Leave out a part to keep it as it is." });
    const change = preview?.text === text.value ? preview.change : null;
    if (change !== shownChange) {
      shownChange = change;
      section.hidden = change === null;
      if (change) {
        const lines = describeChange(change).length + change.warnings.length > 0;
        redraw($("[data-slot=change]"), [lines ? changeLines(change) : h("p", null, "Changes nothing."), change.warnings.map((warning) => h("p", { class: "hv-danger-text" }, warning))]);
        relinquish.hidden = !change.relinquishes;
        acknowledge.hidden = change.warnings.length === 0;
      }
    }
    const ready =
      change !== null &&
      describeChange(change).length + change.warnings.length > 0 &&
      did.input.value === now?.did &&
      (!change.relinquishes || relinquishBox.checked) &&
      (change.warnings.length === 0 || acknowledgeBox.checked);
    previewButton.disabled = problem !== null;
    submit.disabled = !ready;
    loading(previewButton, busy === "preview");
    loading(submit, busy === "submit");
    close.disabled = busy !== null;
    cancel.disabled = busy !== null;
    failureLine.hidden = failure === null;
    failureLine.replaceChildren(...(failure === null ? [] : [h("span", null, errorWords(failure))]));
    // Something it started is under way: Escape, Close and the backdrop wait, so its outcome isn't hidden.
    if (busy) sheet.setAttribute("aria-busy", "true");
    else sheet.removeAttribute("aria-busy");
  }

  const run = async (what: "preview" | "submit", act: () => Promise<void>) => {
    if (busy) return;
    busy = what;
    failure = null;
    sync();
    try {
      await act();
    } catch (cause) {
      failure = cause ?? new Error("That didn't work. Try again.");
    } finally {
      busy = null;
      sync();
    }
  };

  sheet.addEventListener("input", sync, { signal });
  sheet.addEventListener("change", sync, { signal });
  sheet.addEventListener("hv-dialog-close", reset, { signal });
  cancel.addEventListener("click", () => !busy && sheet.close("cancel"), { signal });
  previewButton.addEventListener(
    "click",
    () => {
      const result = parseChanges(text.value);
      if (!("changes" in result)) return;
      const asked = text.value;
      void run("preview", async () => {
        preview = { text: asked, change: await api.spaceIdentity.previewOperation(space.id, result.changes) };
      });
    },
    { signal },
  );
  submit.addEventListener(
    "click",
    () => {
      const result = parseChanges(text.value);
      if (!("changes" in result) || submit.disabled) return;
      const kept: Kept<"operations"> = { kind: "operations", text: text.value, confirmDid: did.input.value, relinquish: relinquishBox.checked, acknowledgeWarnings: acknowledgeBox.checked };
      void run("submit", async () => {
        const done = await confirmed(kept, () =>
          api.spaceIdentity.submitOperation(space.id, result.changes, { confirmDid: kept.confirmDid, relinquish: kept.relinquish, acknowledgeWarnings: kept.acknowledgeWarnings }),
        );
        if (done) {
          sheet.close("confirm");
          reload();
        }
      });
    },
    { signal },
  );

  return {
    open(opener, kept) {
      const now = identity();
      if (!now) return;
      sheet.querySelector(".hv-sheet-titles .hv-sub")!.replaceChildren(h("span", { class: "hv-mono" }, now.did));
      reset();
      did.ask(now.did);
      if (kept) {
        text.value = kept.text;
        did.input.value = kept.confirmDid;
        relinquishBox.checked = kept.relinquish;
        acknowledgeBox.checked = kept.acknowledgeWarnings;
      }
      shownChange = undefined;
      sync();
      openDialog(sheet, opener);
    },
    update() {
      // A new head starts the document over, as a fresh sheet would.
      const now = identity();
      if (!now || now.headCid === head) return;
      head = now.headCid;
      if (!sheet.open) reset();
    },
  };
}
