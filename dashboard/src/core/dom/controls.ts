import { actorFor, WELL_FORMED } from "../data/actors";
import type { AdminApi } from "../data/api";
import { h, type Child } from "./h";

let ids = 0;
const nextId = (prefix: string) => `${prefix}-${(ids += 1)}`;

/** A spinner, named when it's the only sign something is happening. */
export const spinner = (label?: string) => h("span", { class: "hv-spinner", role: label ? "status" : undefined, "aria-label": label, "aria-hidden": label ? undefined : "true" });

/** Core's Switch: a labelled setting with an on and off button; a press while it saves does nothing. */
export function switchRow({
  label,
  description,
  checked,
  loading = false,
  disabled = false,
  error,
  keep,
  after,
  onChange,
}: {
  label: Child;
  description?: Child;
  checked: boolean;
  loading?: boolean;
  disabled?: boolean;
  error?: string;
  /** Keeps focus on it through a redraw (h.ts redraw). */
  keep?: string;
  /** Under the switch, outside what it's described by: a row's own action, such as Reset. */
  after?: Child;
  onChange: (on: boolean) => void;
}): HTMLDivElement {
  const id = nextId("switch");
  const described = [error && `${id}-error`, description && `${id}-description`].filter(Boolean).join(" ");
  return h(
    "div",
    { class: "hv-setting" },
    h(
      "div",
      { class: "hv-setting-text" },
      h("label", { for: id, class: "hv-setting-label" }, label),
      description && h("p", { id: `${id}-description`, class: "hv-sub" }, description),
      error && h("p", { id: `${id}-error`, class: "hv-field-error" }, error),
    ),
    h(
      "div",
      { class: "hv-switch-control" },
      loading && spinner(),
      h(
        "button",
        {
          id,
          type: "button",
          role: "switch",
          class: "hv-switch",
          "aria-checked": String(checked),
          "aria-describedby": described || undefined,
          "aria-invalid": error ? "true" : undefined,
          "aria-busy": loading ? "true" : undefined,
          disabled,
          "data-keep": keep,
          onclick: () => !loading && onChange(!checked),
        },
        h("span", { class: "hv-switch-thumb", "aria-hidden": "true" }),
      ),
      after,
    ),
  );
}

/** Sets a field's error and helper (the design system's Field markup), each named by its control. */
export function fieldMessage(field: HTMLElement, { error, helper }: { error?: string | null; helper?: string | null }): void {
  const control = field.querySelector<HTMLElement>("input, select, textarea")!;
  const errorLine = field.querySelector<HTMLElement>(".hv-field-error")!;
  const helperLine = field.querySelector<HTMLElement>(".hv-field-helper");
  errorLine.textContent = error ?? "";
  errorLine.hidden = !error;
  if (helperLine) {
    helperLine.textContent = helper ?? "";
    helperLine.hidden = !helper;
  }
  field.classList.toggle("hv-field--invalid", Boolean(error));
  if (error) control.setAttribute("aria-invalid", "true");
  else control.removeAttribute("aria-invalid");
  const described = [error && errorLine.id, helper && helperLine?.id].filter(Boolean).join(" ");
  if (described) control.setAttribute("aria-describedby", described);
  else control.removeAttribute("aria-describedby");
}

/** A name over its DID; with no name, the DID's handle once the instance confirms it. */
export function identity(api: AdminApi, name: string | undefined, did: string | null | undefined): HTMLSpanElement {
  const shown = h("span", { class: "hv-identity-name" }, name ?? did ?? "Unknown");
  const root = h("span", { class: "hv-identity" }, shown, name && did && h("span", { class: "hv-identity-did" }, did));
  if (!name && did && WELL_FORMED.test(did)) {
    void actorFor(api, did).then((actor) => {
      if (!actor.handle) return;
      shown.textContent = `@${actor.handle}`;
      root.append(h("span", { class: "hv-identity-did" }, did));
    });
  }
  return root;
}
