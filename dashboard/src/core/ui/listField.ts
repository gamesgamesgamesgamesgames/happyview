import { icon } from "@happyview/design-system/behaviors";
import { h, type Child } from "../dom/h";
import { editRow, splitItems, withTail, type SplitOptions } from "./listRows";

let lists = 0;

export type ListField = { element: HTMLFieldSetElement; get(): string[]; set(rows: string[]): void };

/**
 * A list typed one item a row. Typing in the last row opens another, ×
 * removes one, Backspace in an empty row joins the one above, and pasting a
 * list adds each of its items as a row, split as `split` says. Rows stay as
 * typed; callers take `itemsOf` when they save.
 */
export function listField({
  label,
  help,
  itemLabel,
  placeholder,
  problem,
  split,
  onChange,
}: {
  label: string;
  help?: Child;
  /** Each row's name for a screen reader: "Redirect URI 2". */
  itemLabel: (index: number) => string;
  placeholder?: string;
  problem?: (value: string) => string | null;
  split?: SplitOptions;
  onChange?: (rows: string[]) => void;
}): ListField {
  const id = `hv-list-${++lists}`;
  let rows: string[] = [""];
  const list = h("ul", { class: "hv-pattern-rows" });
  const element = h(
    "fieldset",
    { class: "hv-section hv-list-input", "aria-describedby": help ? `${id}-help` : undefined },
    h("legend", { class: "hv-setting-label" }, label),
    help && h("p", { id: `${id}-help`, class: "hv-sub" }, help),
    list,
  );

  const inputAt = (i: number) => list.querySelectorAll<HTMLInputElement>("input")[i];
  const changed = (next: string[], focus?: number) => {
    rows = next;
    draw();
    if (focus !== undefined) inputAt(Math.min(focus, rows.length - 1))?.focus();
    onChange?.(rows);
  };

  const row = (i: number) => {
    const inputId = `${id}-${i}`;
    const input = h("input", { id: inputId, class: "hv-input hv-mono", autocomplete: "off", spellcheck: "false", autocapitalize: "off" });
    input.value = rows[i]!;
    input.addEventListener("input", () => {
      const at = [...list.children].indexOf(item);
      rows = editRow(rows, at, input.value);
      sync();
      onChange?.(rows);
    });
    input.addEventListener("paste", (event) => {
      const items = splitItems(event.clipboardData?.getData("text") ?? "", split);
      // One item pastes as typing does; a list becomes rows.
      if (items.length < 2) return;
      event.preventDefault();
      const at = [...list.children].indexOf(item);
      const next = [...rows];
      const before = next[at]!;
      next.splice(at, 1, ...(before.trim() ? [before, ...items] : items));
      changed(withTail(next), at);
    });
    input.addEventListener("keydown", (event) => {
      const at = [...list.children].indexOf(item);
      if (event.key !== "Backspace" || input.value !== "" || rows.length < 2 || at === 0) return;
      event.preventDefault();
      // Focus the row above, not the page.
      changed(withTail(rows.filter((_, j) => j !== at)), at - 1);
    });
    const field = h("div", { class: "hv-field" }, h("label", { for: inputId, class: "hv-visually-hidden" }, itemLabel(i)), input);
    const item = h("li", { class: "hv-inline" }, field);
    return item;
  };

  /** Each row's placeholder, error and remove button, as its value stands. */
  function sync(): void {
    while (list.children.length < rows.length) list.append(row(list.children.length));
    while (list.children.length > rows.length) list.lastElementChild!.remove();
    [...list.children].forEach((item, i) => {
      const value = rows[i]!;
      const input = item.querySelector("input")!;
      const field = item.querySelector<HTMLElement>(".hv-field")!;
      if (i === rows.length - 1 && placeholder) input.placeholder = placeholder;
      else input.removeAttribute("placeholder");
      const error = value.trim() && problem ? problem(value) : null;
      const errorId = `${input.id}-error`;
      field.classList.toggle("hv-field--invalid", Boolean(error));
      field.querySelector(".hv-field-error")?.remove();
      if (error) {
        field.append(h("p", { id: errorId, class: "hv-field-error" }, error));
        input.setAttribute("aria-invalid", "true");
        input.setAttribute("aria-describedby", errorId);
      } else {
        input.removeAttribute("aria-invalid");
        input.removeAttribute("aria-describedby");
      }
      const remove = item.querySelector<HTMLButtonElement>(".hv-icon-button");
      if (!value) remove?.remove();
      else if (remove) {
        remove.setAttribute("aria-label", `Remove ${value}`);
        remove.dataset.tooltip = `Remove ${value}`;
      } else {
        item.append(
          h(
            "button",
            {
              type: "button",
              class: "hv-icon-button hv-icon-button--ghost",
              "aria-label": `Remove ${value}`,
              "data-tooltip": `Remove ${value}`,
              onclick: () => {
                const at = [...list.children].indexOf(item);
                changed(withTail(rows.length > 1 ? rows.filter((_, j) => j !== at) : [""]), at);
              },
            },
            icon("close"),
          ),
        );
      }
    });
  }

  function draw(): void {
    list.replaceChildren();
    sync();
    [...list.querySelectorAll("input")].forEach((input, i) => (input.value = rows[i]!));
  }

  draw();
  return {
    element,
    get: () => rows,
    set(next) {
      rows = next.length ? next : [""];
      draw();
    },
  };
}
