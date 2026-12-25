import { openDialog } from "@happyview/design-system/behaviors";
import type { ScriptVariable } from "../../data/types";
import { badge, cloneFrom, timestamp } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { button, emptyState, h, redraw, skeleton } from "../../dom/h";
import { pending, resource } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { focusToolbar } from "../toolbar";

/** A variable's row: encrypted, or unreadable with this instance's key, and offered to set again either way. */
export function envVarRow(
  variable: ScriptVariable,
  trash: HTMLTemplateElement,
  onSetAgain: (event: Event) => void,
  onDelete: (event: Event) => void,
): HTMLElement {
  const [again, againLabel] = variable.unreadable ? ["Set again", `Set ${variable.key} again`] : ["Replace value", `Replace ${variable.key}'s value`];
  const label = `Delete ${variable.key}`;
  return h(
    "div",
    { class: "hv-setting" },
    h("span", { class: "hv-setting-label hv-mono" }, variable.key),
    h(
      "span",
      { class: "hv-inline" },
      h(
        "span",
        { class: "hv-setting-value" },
        variable.unreadable ? badge("can't be read with this instance's key", "danger") : h("span", { class: "hv-muted" }, "encrypted"),
        variable.updatedAt && h("span", { class: "hv-sub" }, "set ", timestamp(variable.updatedAt, true)),
      ),
      button(
        { "aria-label": againLabel, "data-keep": `env-again-${variable.key}`, "data-needs": "script-variables:create", onclick: onSetAgain },
        again,
      ),
      h(
        "button",
        {
          type: "button",
          class: "hv-icon-button hv-icon-button--danger",
          "aria-label": label,
          "data-tooltip": label,
          "data-keep": `env-delete-${variable.key}`,
          "data-needs": "script-variables:delete",
          onclick: onDelete,
        },
        cloneFrom(trash),
      ),
    ),
  );
}

/**
 * Script variables, as `ctx.env` (GET /admin/script-variables). Only keys:
 * values are encrypted and the API never returns them, only whether this
 * instance's key can still read them. Setting a key that exists replaces its
 * value, so the dialog says so and asks in danger tone.
 */
export function envPanel(panel: HTMLElement, root: HTMLElement, { api }: CoreInstance, signal: AbortSignal): void {
  const within = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const searchSlot = within<HTMLElement>("[data-slot=search]");
  const search = within<HTMLInputElement>("[data-hv-search] input");
  const add = within<HTMLButtonElement>("[data-action=add]");
  const slot = within<HTMLElement>("[data-slot=list]");
  const setting = root.querySelector<HTMLDialogElement>("#script-env-set")!;
  const deleting = root.querySelector<HTMLDialogElement>("#script-env-delete")!;
  const trash = root.querySelector<HTMLTemplateElement>("template[data-icon=trash]")!;
  const key = setting.querySelector<HTMLInputElement>("#script-env-key")!;
  const value = setting.querySelector<HTMLTextAreaElement>("#script-env-value")!;
  const note = setting.querySelector<HTMLElement>("[data-slot=replacing]")!;
  const title = setting.querySelector<HTMLElement>(".hv-dialog-title")!;
  const confirm = setting.querySelector<HTMLButtonElement>("[data-confirm]")!;
  const cancel = setting.querySelector<HTMLButtonElement>("[data-hv-close=cancel]")!;
  const variables = resource(() => api.listScriptVariables(), draw, signal);
  let query = "";
  let deleteKey: string | null = null;

  const replacing = () => {
    const loaded = variables.get();
    return loaded.status === "ready" && loaded.data.some((v) => v.key === key.value.trim());
  };
  const tone = () => {
    const danger = replacing();
    note.hidden = !danger;
    title.textContent = danger ? `Replace ${key.value.trim()}'s value?` : "Add a variable";
    confirm.querySelector(".hv-button-body > span:last-child")!.textContent = danger ? "Replace value" : "Save variable";
    confirm.classList.toggle("hv-button--danger", danger);
    confirm.classList.toggle("hv-button--primary", !danger);
  };
  const openSet = (existing: string, opener: HTMLElement) => {
    key.value = existing;
    key.readOnly = existing !== "";
    value.value = "";
    tone();
    cancel.autofocus = false;
    key.autofocus = !existing;
    value.autofocus = Boolean(existing);
    openDialog(setting, opener);
  };

  key.addEventListener("input", tone, { signal });
  add.addEventListener("click", () => openSet("", add), { signal });
  search.addEventListener(
    "input",
    () => {
      query = search.value;
      draw();
    },
    { signal },
  );
  confirming(
    setting,
    async () => {
      await api.setScriptVariable(key.value.trim(), value.value);
      variables.reload();
    },
    {},
    signal,
  );
  confirming(
    deleting,
    async () => {
      if (!deleteKey) return;
      await api.deleteScriptVariable(deleteKey);
      variables.reload();
    },
    { after: focusToolbar },
    signal,
  );

  function draw(): void {
    const loaded = variables.get();
    const list = loaded.status === "ready" ? loaded.data : [];
    searchSlot.hidden = list.length === 0;
    add.hidden = loaded.status === "error";
    const q = query.trim().toLowerCase();
    const shown = list.filter((v) => v.key.toLowerCase().includes(q));
    redraw(
      slot,
      loaded.status === "loading"
        ? skeleton("Loading variables…", 3)
        : (pending(loaded, "variables", variables.reload) ??
            (list.length === 0
              ? emptyState("No variables yet")
              : shown.length === 0
                ? emptyState(`No variable matches “${query.trim()}”`)
                : h(
                    "section",
                    { class: "hv-section", "aria-labelledby": "env-heading" },
                    h("h2", { id: "env-heading", class: "hv-section-title" }, "variables"),
                    shown.map((variable) =>
                      envVarRow(
                        variable,
                        trash,
                        (event) => openSet(variable.key, event.currentTarget as HTMLElement),
                        (event) => {
                          deleteKey = variable.key;
                          deleting.querySelector(".hv-dialog-title")!.textContent = `Delete ${variable.key}?`;
                          openDialog(deleting, event.currentTarget as HTMLElement);
                        },
                      ),
                    ),
                  ))),
    );
    if (setting.open) tone();
  }
  draw();
}
