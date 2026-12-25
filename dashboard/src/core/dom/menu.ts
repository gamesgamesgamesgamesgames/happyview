import { icon, menus, onPage, type IconRef } from "@happyview/design-system/behaviors";
import { frag, h, type Child } from "./h";

onPage(menus);

/**
 * The design system's Menu (Menu.astro, `fill`) as a field's choice of one,
 * built at runtime: its options as radio items, the choice on its button.
 * The design system's menu behaviour runs it; `onSelect` gets the value.
 */
export function choiceMenu({
  id,
  options,
  value,
  labelledby,
  describedby,
  disabled = false,
  fill = true,
  label,
  onSelect,
}: {
  id: string;
  /** Its choices, with a separator between groups of them. */
  options: ({ value: string; label: string } | { separator: true })[];
  value: string;
  labelledby?: string;
  describedby?: string;
  disabled?: boolean;
  /** As wide as its field; a toolbar's menu isn't. */
  fill?: boolean;
  /** The button's words, where they say more than the choice ("Status: any"). */
  label?: string;
  onSelect: (value: string) => void;
}): HTMLDivElement {
  const current = options.find((option) => "value" in option && option.value === value);
  const menu = h(
    "div",
    { class: fill ? "hv-menu hv-menu--fill" : "hv-menu", "data-hv-menu": true, id },
    h(
      "button",
      {
        type: "button",
        id: `${id}-button`,
        class: "hv-button",
        "data-keep": `${id}-button`,
        "aria-haspopup": "menu",
        "aria-expanded": "false",
        "aria-controls": `${id}-list`,
        "aria-labelledby": labelledby ? `${labelledby} ${id}-button` : undefined,
        "aria-describedby": describedby,
        disabled,
      },
      h("span", { class: "hv-button-body" }, h("span", null, label ?? (current && "label" in current ? current.label : value || "Choose"))),
      h("span", { class: "hv-button-split", "aria-hidden": "true" }, icon("caret")),
    ),
    h(
      "ul",
      { id: `${id}-list`, role: "menu", "aria-labelledby": `${id}-button`, class: "hv-menu-list", hidden: true },
      options.map((option) =>
        "separator" in option
          ? h("li", { role: "separator", class: "hv-menu-separator" })
          : h(
              "li",
              { role: "none" },
              h(
                "button",
                { type: "button", value: option.value, role: "menuitemradio", "aria-checked": String(option.value === value), class: "hv-menu-item" },
                option.label,
                option.value === value && h("span", { class: "hv-menu-check", "aria-hidden": "true" }, "✓"),
              ),
            ),
      ),
    ),
  );
  menu.addEventListener("hv-menu-select", (event) => onSelect((event as CustomEvent<{ value: string }>).detail.value));
  return menu;
}

const actions = new WeakMap<HTMLElement, ActionEntry[]>();

export type ActionItem = {
  label: string;
  /** A quieter second line: a role, a status. */
  detail?: string;
  /** Greyed, still selectable: a group that's disconnected. */
  muted?: boolean;
  /** Stays focusable, so a keyboard user learns it exists, but does nothing. */
  disabled?: boolean;
  tone?: "danger";
  /** One of a set of choices, shown and announced as chosen or not. */
  checked?: boolean;
  icon?: IconRef;
  /** A page here; a click follows it. Otherwise `onSelect` runs. */
  href?: string;
  onSelect?: () => void;
};
export type ActionEntry = ActionItem | { separator: true };

/**
 * The design system's Menu (Menu.astro) of actions, built at runtime: a
 * `well` button for the sidebar and top bar, or an icon alone named by
 * `label`, and items that are links or run `onSelect`. The design system's
 * menu behaviour runs it.
 */
export function actionMenu({
  id,
  label,
  items,
  icon: glyph,
  appearance = "well",
  into,
}: {
  id: string;
  label: Child;
  items: ActionEntry[];
  /** A design-system glyph, or core's own drawn into a node. */
  icon?: IconRef | Node;
  /** `button` and `primary` are split buttons: the label, then a caret. */
  appearance?: "well" | "icon" | "button" | "primary";
  into?: HTMLElement;
}): HTMLElement {
  const shape = JSON.stringify([id, frag(label).textContent, glyph, appearance, items]);
  if (into && into.dataset.shape === shape) {
    actions.set(into, items);
    return into;
  }
  const menu = into ?? h("div");
  menu.dataset.shape = shape;
  menu.className = "hv-menu";
  menu.setAttribute("data-hv-menu", "");
  const named = appearance === "icon" ? (frag(label).textContent ?? undefined) : undefined;
  const button = h(
    "button",
    {
      type: "button",
      id: `${id}-button`,
      class: appearance === "icon" ? "hv-icon-button" : appearance === "well" ? "hv-well-button" : appearance === "primary" ? "hv-button hv-button--primary" : "hv-button",
      "aria-label": named,
      "data-tooltip": named,
      "data-keep": `${id}-button`,
      "aria-haspopup": "menu",
      "aria-expanded": "false",
      "aria-controls": `${id}-list`,
    },
    appearance === "icon" || appearance === "well" ? glyph && (glyph instanceof Node ? glyph : icon(glyph)) : null,
    appearance === "well" && [h("span", { class: "hv-well-label" }, label), icon("chevron-down")],
    (appearance === "button" || appearance === "primary") && [
      h("span", { class: "hv-button-body" }, glyph && (glyph instanceof Node ? glyph : icon(glyph)), h("span", null, label)),
      h("span", { class: "hv-button-split", "aria-hidden": "true" }, icon("caret")),
    ],
  );
  const list = h(
    "ul",
    { id: `${id}-list`, role: "menu", "aria-labelledby": `${id}-button`, class: "hv-menu-list", hidden: true },
    items.map((entry, index) => {
      if ("separator" in entry) return h("li", { role: "separator", class: "hv-menu-separator" });
      const classes = ["hv-menu-item", entry.tone === "danger" && "hv-menu-item--danger", entry.muted && "hv-menu-item--muted"].filter(Boolean).join(" ");
      const content = [
        entry.icon && icon(entry.icon),
        entry.detail ? h("span", { class: "hv-menu-item-text" }, h("span", null, entry.label), h("span", { class: "hv-menu-detail" }, entry.detail)) : entry.label,
        entry.checked && h("span", { class: "hv-menu-check", "aria-hidden": "true" }, "✓"),
      ];
      const attrs = {
        role: entry.checked === undefined ? "menuitem" : "menuitemradio",
        "aria-checked": entry.checked === undefined ? undefined : String(entry.checked),
        "aria-disabled": entry.disabled ? "true" : undefined,
        class: classes,
      };
      return h(
        "li",
        { role: "none" },
        entry.href ? h("a", { ...attrs, href: entry.href }, content) : h("button", { ...attrs, type: "button", value: String(index) }, content),
      );
    }),
  );
  const active = document.activeElement;
  const kept = active instanceof HTMLElement && menu.contains(active) ? active.dataset.keep : undefined;
  menu.replaceChildren(button, list);
  if (kept === button.dataset.keep) button.focus();
  if (!actions.has(menu)) {
    menu.addEventListener("hv-menu-select", (event) => {
      const entry = actions.get(menu)?.[Number((event as CustomEvent<{ value: string }>).detail.value)];
      if (entry && !("separator" in entry) && !entry.href && !entry.disabled) entry.onSelect?.();
    });
  }
  actions.set(menu, items);
  return menu;
}

