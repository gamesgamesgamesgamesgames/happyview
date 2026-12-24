import type { ScriptStats, ScriptSummary } from "../../data/types";
import { badge, cloneFrom, stacked } from "../../dom/bits";
import { button, emptyState, fact, h, redraw, skeleton } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { pending, resource } from "../../dom/resource";
import { formatBytes, formatCount, formatMs } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { listing } from "../../ui/listing";
import { applyList } from "@happyview/design-system/behaviors";
import { editedBadge, handles } from "../../ui/memberName";
import { eventLabel, familyOf, filterScripts, migrationHint, SCRIPT_SORTS, scriptFilters } from "./rules";

type View = "compact" | "cards";
const VIEW_KEY = "hv-script-view";

function storedView(): View {
  try {
    return localStorage.getItem(VIEW_KEY) === "cards" ? "cards" : "compact";
  } catch {
    return "compact";
  }
}

/** The stat band under a script card (Figma 14:3226): runtime, memory and runs, each over the last 24 hours. */
export function runStats(stats: ScriptStats | undefined): HTMLElement | null {
  if (!stats) return null;
  const tile = (label: string, value: string) => h("div", { class: "hv-stat" }, h("dt", null, label), h("dd", null, value));
  return h(
    "dl",
    { class: "hv-stats hv-stats--card" },
    tile("avg runtime · 24h", stats.meanMs === null ? "—" : formatMs(stats.meanMs).replace(" ", "")),
    tile("peak memory · 24h", stats.peakMemoryBytes === null ? "—" : formatBytes(stats.peakMemoryBytes).replace(" ", "")),
    tile("runs · 24h", formatCount(stats.runs)),
  );
}

/**
 * Every script on the instance (Figma 14:3820 compact, 14:3226 cards). A
 * compact row reads "xrpc.query // nsid" with its language; a card adds the
 * description, last update and the last day's runs.
 */
export function scriptListPanel(panel: HTMLElement, root: HTMLElement, { api, basePath }: CoreInstance, signal: AbortSignal): void {
  const within = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const state = within<HTMLElement>("[data-slot=state]");
  const derelictSlot = within<HTMLElement>("[data-slot=derelict]");
  const listed = within<HTMLElement>("[data-slot=listing]");
  const search = within<HTMLInputElement>("[data-hv-search] input");
  const viewSlot = within<HTMLElement>("[data-slot=view]");
  const slot = within<HTMLElement>("[data-slot=list]");
  const filterPanel = within<HTMLElement>("#script-filters");
  const add = within<HTMLAnchorElement>("[data-add]");
  const icons = {
    cards: root.querySelector<HTMLTemplateElement>("template[data-icon=cards]")!,
    rows: root.querySelector<HTMLTemplateElement>("template[data-icon=rows]")!,
  };
  const handle = handles(api);
  const shapes = new Map<string, string>();
  let query = "";
  let view = storedView();
  add.href = `${basePath}${corePaths.newScript()}`;

  const controls = listing(panel, "script", { sort: "name", descending: false, filters: {} }, () => draw(), signal);
  const scripts = resource(() => api.listScripts(), draw, signal, { basePath, key: "scripts" });
  const derelict = resource(() => api.listDerelictHooks().catch(() => []), draw, signal);
  search.addEventListener(
    "input",
    () => {
      query = search.value;
      draw();
    },
    { signal },
  );

  /** A choice filter offers what the loaded scripts have. */
  const choices = (id: string, options: { value: string; label: string }[]) => {
    const shape = JSON.stringify(options);
    if (shapes.get(id) === shape) return;
    shapes.set(id, shape);
    const menu = choiceMenu({
      id: `script-filters-${id}`,
      labelledby: `script-filters-${id}-label`,
      options: [{ value: "", label: "Any" }, ...options],
      value: controls.get().filters[id]?.choice ?? "",
      onSelect: () => {},
    });
    menu.dataset.filter = id;
    filterPanel.querySelector(`[data-filter=${id}]`)!.replaceWith(menu);
    controls.set(controls.get());
  };

  const clearAll = () => {
    query = "";
    search.value = "";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    controls.set({ ...controls.get(), filters: {} });
    draw();
  };

  const toggle = () => {
    const compact = view === "compact";
    const name = compact ? "Show details" : "Hide details";
    return h(
      "button",
      {
        type: "button",
        class: "hv-icon-button hv-icon-button--secondary",
        "aria-label": name,
        "data-tooltip": name,
        "data-keep": "script-view",
        onclick: () => {
          view = compact ? "cards" : "compact";
          try {
            localStorage.setItem(VIEW_KEY, view);
          } catch {
            // A convenience only.
          }
          draw();
        },
      },
      cloneFrom(compact ? icons.cards : icons.rows),
    );
  };

  const row = (script: ScriptSummary) => {
    const event = eventLabel(script.id);
    return h(
      "li",
      null,
      h(
        "article",
        { class: "hv-row" },
        h(
          "div",
          { class: "hv-row-main" },
          h(
            "div",
            { class: "hv-row-head" },
            h(
              "h2",
              { class: "hv-row-title" },
              h(
                "a",
                { class: "hv-row-link", href: `${basePath}${corePaths.script(script.id)}` },
                event ?? h("span", { class: "hv-mono" }, h("span", { class: "hv-muted" }, `${script.trigger} // `), script.nsid),
              ),
            ),
            h(
              "span",
              { class: "hv-inline" },
              editedBadge(script.editedSinceDeploy, handle, signal),
              !familyOf(script.id) && badge("malformed", "danger"),
              script.needsMigration?.length ? h("span", { title: migrationHint(script.needsMigration) }, badge("needs migration", "warning")) : null,
              script.module ? h("span", { title: `Built from ${script.module.path}` }, badge("module")) : !script.runnable && badge("no interpreter", "danger"),
              script.source === "project" && !script.module && badge("project file"),
              !script.module && badge(script.language),
            ),
          ),
          view === "cards" &&
            h(
              "dl",
              { class: "hv-facts hv-facts--two" },
              fact("description", script.description ?? h("span", { class: "hv-muted" }, "none")),
              fact("last updated", script.updatedAt ? stacked(script.updatedAt) : h("span", { class: "hv-muted" }, "unknown")),
            ),
          view === "cards" && runStats(script.stats),
        ),
        h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→"),
      ),
    );
  };

  const derelictNotice = () => {
    const state = derelict.get();
    const hooks = state.status === "ready" ? state.data : [];
    return (
      hooks.length > 0 &&
      h(
        "div",
        { class: "hv-notice hv-stack", role: "status" },
        h("p", null, hooks.length === 1 ? "1 script on a plugin hook never runs:" : `${hooks.length} scripts on plugin hooks never run:`),
        h(
          "ul",
          { class: "hv-plain-list" },
          hooks.map((hook) =>
            h(
              "li",
              null,
              h("a", { class: "hv-mono", href: `${basePath}${corePaths.script(hook.triggerId)}` }, hook.path ?? hook.triggerId),
              ` (${hook.reason === "plugin_not_installed" ? `${hook.pluginId} isn't installed` : `${hook.pluginId} doesn't declare ${hook.hook}`})`,
            ),
          ),
        ),
      )
    );
  };

  function draw(): void {
    redraw(derelictSlot, derelictNotice());
    const loaded = scripts.get();
    const list = loaded.status === "ready" ? loaded.data : [];
    const filters = scriptFilters(list);
    for (const def of filters) if (def.kind === "choice" && def.id !== "source" && def.id !== "family") choices(def.id, def.options);
    const failed = loaded.status === "error";
    const empty = loaded.status === "ready" && list.length === 0;
    listed.hidden = failed || empty;
    redraw(
      state,
      failed
        ? pending(loaded, "scripts", scripts.reload)
        : empty &&
            emptyState(
              "No scripts yet",
              h("p", null, "A script handles a lexicon's records, answers its endpoint, or runs on repo events, jobs, and plugin hooks."),
            ),
    );
    if (empty) state.firstElementChild!.append(h("div", { class: "hv-state-action" }, add.cloneNode(true)));
    if (failed || empty) return;
    redraw(viewSlot, toggle());
    const shown = applyList(filterScripts(list, query), controls.get(), SCRIPT_SORTS, filters, (a, b) => a.id.localeCompare(b.id));
    redraw(
      slot,
      loaded.status === "loading"
        ? skeleton("Loading scripts…")
        : shown.length === 0
          ? h(
              "div",
              { class: "hv-state hv-state--empty" },
              h("h2", { class: "hv-state-title" }, "No scripts match"),
              h("div", { class: "hv-state-action" }, button({ onclick: clearAll }, "Clear filters")),
            )
          : h("ul", { class: "hv-rows", "data-wide": "grid", "aria-label": "Scripts" }, shown.map(row)),
    );
  }
  draw();
}
