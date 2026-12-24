import type { Permission } from "../data/types";
import { switchRow } from "../dom/controls";
import { frag, h, redraw } from "../dom/h";
import { groupState, matchesSearch, permissionDiff, permissionTree, setAll, togglePermission, type GroupState, type PermissionNode } from "./permissionRules";

/** A checkbox for a set of switches: checked when all are on, mixed when some are. */
function groupCheck({ label, state, disabled, keep, onChange }: { label: string; state: GroupState; disabled: boolean; keep: string; onChange: (on: boolean) => void }) {
  const input = h("input", {
    type: "checkbox",
    "aria-label": label,
    checked: state === "on",
    "data-state": state,
    "data-keep": keep,
    disabled,
    onchange: () => onChange(state !== "on"),
  });
  input.indeterminate = state === "mixed";
  return h("span", { class: "hv-perm-check" }, input);
}

export type Picker = { get(): Set<string>; set(value: Set<string>, saved?: string[]): void };

/**
 * PermissionPicker.astro (ported from HappyView's user editor): a search, the
 * permissions by category as switches, each under the one it needs, linked
 * keys kept consistent, and what changed against `saved` marked on each row
 * and counted at the top. A checkbox turns a category, or everything shown,
 * on or off. A permission `grantable` refuses can't be switched.
 */
export function permissionPicker(
  root: HTMLElement,
  { catalog, grantable = () => true, disabled = false, onChange }: { catalog: Permission[]; grantable?: (key: string) => boolean; disabled?: boolean; onChange?: (value: Set<string>) => void },
  signal: AbortSignal,
): Picker {
  const search = root.querySelector<HTMLInputElement>("[data-hv-search] input")!;
  const tally = root.querySelector<HTMLElement>("[data-slot=tally]")!;
  const all = root.querySelector<HTMLLabelElement>("[data-slot=all]")!;
  const allBox = all.querySelector("input")!;
  const allText = all.querySelector("[data-slot=all-label]") ?? all.appendChild(h("span", { "data-slot": "all-label" }));
  let allChange: (on: boolean) => void = () => {};
  allBox.addEventListener("change", () => allChange(allBox.dataset.state !== "on"), { signal });
  const slot = root.querySelector<HTMLElement>("[data-slot=groups]")!;
  const keys = new Set(catalog.map((p) => p.key));
  let value = new Set<string>();
  let saved: string[] | undefined;

  const change = (next: Set<string>) => {
    value = next;
    draw();
    onChange?.(value);
  };

  const draw = () => {
    const query = search.value;
    const chosen = [...value].filter((k) => keys.has(k)).length;
    const diff = saved ? permissionDiff(saved.filter((k) => keys.has(k)), new Set([...value].filter((k) => keys.has(k)))) : null;
    const groups = new Map<string, Permission[]>();
    for (const p of catalog) if (matchesSearch(p, query)) groups.set(p.category, [...(groups.get(p.category) ?? []), p]);
    const shown = [...groups.values()].flatMap((list) => list.map((p) => p.key));
    const check = (list: string[]) => ({
      state: groupState(list, value, grantable),
      disabled: disabled || !list.some(grantable),
      onChange: (on: boolean) => change(setAll(value, list, on, catalog, grantable)),
    });
    const row = (node: PermissionNode): HTMLElement => {
      const p = node.permission;
      const added = diff?.added.includes(p.key);
      const removed = diff?.removed.includes(p.key);
      const toggle = switchRow({
        label: [
          p.name,
          (added || removed) &&
            h("span", { class: added ? "hv-perm-dot hv-perm-dot--added" : "hv-perm-dot hv-perm-dot--removed" }, h("span", { class: "hv-visually-hidden" }, added ? " (added)" : " (removed)")),
        ],
        description: p.description || h("span", { class: "hv-mono" }, p.key),
        checked: value.has(p.key),
        disabled: disabled || !grantable(p.key),
        keep: `perm-${p.key}`,
        onChange: (next) => change(togglePermission(value, p.key, next, catalog, grantable)),
      });
      if (node.children.length === 0) return toggle;
      return h("div", { class: "hv-perm-branch" }, toggle, h("div", { class: "hv-perm-children", role: "group", "aria-label": `Needs ${p.name}` }, node.children.map(row)));
    };

    tally.replaceChildren(
      frag(
      h("p", { class: "hv-sub" }, `${chosen} of ${catalog.length}`),
      diff &&
        (diff.added.length > 0 || diff.removed.length > 0) &&
        h(
          "p",
          { class: "hv-sub hv-perm-diff" },
          diff.added.length > 0 && h("span", { class: "hv-perm-count hv-perm-count--added" }, `+${diff.added.length} added`),
          diff.removed.length > 0 && h("span", { class: "hv-perm-count hv-perm-count--removed" }, `−${diff.removed.length} removed`),
        ),
      ),
    );
    const every = check(shown);
    all.hidden = shown.length === 0;
    allText.textContent = query ? "All matches" : "All permissions";
    allBox.checked = every.state === "on";
    allBox.indeterminate = every.state === "mixed";
    allBox.dataset.state = every.state;
    allBox.disabled = every.disabled;
    allChange = every.onChange;
    redraw(
      slot,
      groups.size === 0
        ? h("p", { class: "hv-muted" }, `No permission matches "${query}".`)
        : h(
            "div",
            { class: "hv-perm-groups" },
            [...groups].map(([category, list]) =>
              h(
                "section",
                { class: "hv-section hv-perm-group", "aria-label": category },
                h("div", { class: "hv-perm-group-head" }, groupCheck({ label: `All ${category}`, keep: `perm-all-${category}`, ...check(list.map((p) => p.key)) }), h("h3", { class: "hv-perm-group-title" }, category)),
                h("div", { class: "hv-perm-list" }, permissionTree(list, catalog).map(row)),
              ),
            ),
          ),
    );
  };

  search.addEventListener("input", draw, { signal });
  return {
    get: () => value,
    set: (next, before) => {
      value = new Set(next);
      saved = before;
      search.value = "";
      search.dispatchEvent(new Event("input", { bubbles: true }));
    },
  };
}
