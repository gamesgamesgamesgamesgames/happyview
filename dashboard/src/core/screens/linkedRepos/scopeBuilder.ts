import { button, h, redraw } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { BASE_SCOPE, BLANK_ROW, builtScopes, cannotUpsert, grantProblem, orderActions, presetApplied, PUBLISHING_PRESET, REPO_ACTIONS, rowProblem, SCOPE_PREFIXES, scopeRow, scopeRows, withPreset, type ScopeRow } from "./scopes";

/**
 * A grant's scopes, a row each: a prefix, its value, and for a repo the
 * actions it may take. `atproto` is always first and isn't a row. A pasted
 * list of scopes becomes rows; a trailing blank row takes the next one.
 */
export function scopeBuilder(slot: HTMLElement, onChange: () => void): { scopes: () => string; problem: () => string | null; reset: () => void } {
  let rows: ScopeRow[] = [{ ...BLANK_ROW }];
  const preview = h("p", { class: "hv-mono hv-break hv-sub", id: "repo-scopes-preview" });
  const generic = h("p", { class: "hv-notice hv-notice--danger", role: "note" }, "transition:generic writes to any collection in the repo, and a grant's scopes can't be narrowed later. Name the collections instead.");
  const list = h("ul", { class: "hv-scope-rows", "aria-label": "Scopes" });
  const presets = h("div", { class: "hv-inline" });

  const trailing = () => {
    const last = rows[rows.length - 1];
    if (!last || last.rest.trim()) rows = [...rows, { ...BLANK_ROW }];
  };
  const set = (next: ScopeRow[]) => {
    rows = next;
    trailing();
    draw();
    onChange();
  };
  const refresh = () => {
    preview.textContent = builtScopes(rows);
    generic.hidden = !rows.some((r) => r.prefix === "transition" && r.rest.trim() === "generic");
    for (const [i, row] of rows.entries()) {
      const error = list.querySelector<HTMLElement>(`[data-row-error="${i}"]`);
      const problem = rowProblem(row);
      if (!error) continue;
      error.textContent = problem ?? "";
      error.hidden = !problem;
      list.querySelector(`#scope-${i}-value`)?.toggleAttribute("aria-invalid", Boolean(problem));
      const upsert = list.querySelector<HTMLElement>(`[data-row-upsert="${i}"]`);
      if (upsert) upsert.hidden = !cannotUpsert(row);
    }
  };

  const remove = (i: number) => button({ variant: "ghost", "aria-label": `Remove scope ${i + 1}`, "data-keep": `scope-${i}-remove`, onclick: () => set(rows.filter((_, j) => j !== i)) }, "Remove");

  const rowElement = (row: ScopeRow, i: number): HTMLLIElement => {
    const hint = SCOPE_PREFIXES.find((p) => p.value === row.prefix)?.hint ?? "value";
    const value = h("input", {
      id: `scope-${i}-value`,
      class: "hv-input hv-mono",
      placeholder: hint,
      autocomplete: "off",
      autocapitalize: "none",
      spellcheck: "false",
      "aria-label": `Scope ${i + 1} value`,
      "aria-describedby": `scope-${i}-error`,
      "data-keep": `scope-${i}-value`,
    });
    value.value = row.rest;
    value.addEventListener("input", () => {
      const typed = value.value.trim();
      const whole = SCOPE_PREFIXES.some((p) => typed.startsWith(`${p.value}:`));
      const pasted = whole ? scopeRow(typed) : row.prefix === "repo" && typed.includes("?") ? scopeRow(`repo:${typed}`) : null;
      if (pasted && (whole || pasted.actions.length > 0)) {
        rows = rows.map((r, j) => (j === i ? pasted : r));
        trailing();
        draw();
      } else {
        const grew = !row.rest.trim() && value.value.trim() && i === rows.length - 1;
        row.rest = value.value;
        if (grew) {
          trailing();
          value.nextElementSibling!.replaceWith(remove(i));
          list.append(rowElement(rows[rows.length - 1]!, rows.length - 1));
        }
      }
      refresh();
      onChange();
    });
    value.addEventListener("paste", (event) => {
      const text = event.clipboardData?.getData("text") ?? "";
      if (!/\s/.test(text.trim())) return;
      const pasted = scopeRows(text);
      if (pasted.length === 0) return;
      event.preventDefault();
      set([...rows.slice(0, i), ...pasted, ...rows.slice(i + 1)]);
    });
    const actions =
      row.prefix === "repo" &&
      h(
        "div",
        { class: "hv-check-row", role: "group", "aria-label": `Scope ${i + 1} actions` },
        REPO_ACTIONS.map((action) =>
          h(
            "label",
            { class: "hv-check" },
            h("input", {
              type: "checkbox",
              checked: row.actions.includes(action),
              "data-keep": `scope-${i}-${action}`,
              onchange: (event: Event) => {
                const on = (event.currentTarget as HTMLInputElement).checked;
                row.actions = orderActions(on ? [...row.actions, action] : row.actions.filter((a) => a !== action));
                refresh();
                onChange();
              },
            }),
            action,
          ),
        ),
      );
    return h(
      "li",
      { class: "hv-scope-row" },
      h("span", { id: `scope-${i}-prefix-label`, class: "hv-visually-hidden" }, `Scope ${i + 1} prefix`),
      choiceMenu({
        id: `scope-${i}-prefix`,
        labelledby: `scope-${i}-prefix-label`,
        value: row.prefix,
        options: SCOPE_PREFIXES.map((p) => ({ value: p.value, label: p.value })),
        onSelect: (prefix) => set(rows.map((r, j) => (j === i ? { ...r, prefix, actions: prefix === "repo" ? r.actions : [] } : r))),
      }),
      value,
      i < rows.length - 1 ? remove(i) : h("span"),
      h(
        "span",
        { class: "hv-scope-under" },
        actions,
        h("span", { id: `scope-${i}-error`, class: "hv-field-error", "data-row-error": String(i), hidden: true }),
        row.prefix === "repo" && h("span", { class: "hv-field-helper", "data-row-upsert": String(i), hidden: true }, "Without create, put_record can't write a new record unless the script passes a swap_cid."),
      ),
    );
  };

  function draw(): void {
    const applied = presetApplied(rows, PUBLISHING_PRESET);
    redraw(
      presets,
      button(
        { "aria-pressed": String(applied), "aria-disabled": applied ? "true" : undefined, "data-keep": "scope-preset", onclick: () => !applied && set(withPreset(rows, PUBLISHING_PRESET)) },
        applied ? "Lexicon publishing added" : "Add lexicon publishing",
      ),
    );
    redraw(list, [h("li", { class: "hv-scope-row" }, h("input", { class: "hv-input hv-scope-base hv-mono", value: BASE_SCOPE, readonly: true, "aria-label": "Always included" })), rows.map(rowElement)]);
    refresh();
  }

  redraw(slot, [presets, list, generic, h("p", { class: "hv-field-helper" }, "Requested as: ", preview)]);
  draw();
  return {
    scopes: () => builtScopes(rows),
    problem: () => grantProblem(rows),
    reset: () => set([{ ...BLANK_ROW }]),
  };
}
