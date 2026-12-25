import { attention, type CataloguePlugin, type InstalledPlugin } from "../../data/plugins";
import { badge } from "../../dom/bits";
import { button, emptyState, fact, h, skeleton, type Child } from "../../dom/h";
import { failed, type Loaded } from "../../dom/resource";
import { corePaths } from "../../routes";
import { installedFrom, listNames, registryKey, searchPlugins, sortInstalled, sortRegistry, typeOptions, type PluginParams, type PluginScope, type PluginSort } from "./rules";

export type PluginsState = {
  scope: PluginScope;
  installed: Loaded<{ plugins: InstalledPlugin[]; encryptionConfigured: boolean }>;
  catalogue: Loaded<CataloguePlugin[]>;
  query: string;
  type: string;
  sort: PluginSort;
  basePath: string;
  /** A scope's address with these changes to the search. */
  at: (scope: PluginScope, changes?: PluginParams) => string;
  onChange: (changes: PluginParams) => void;
  onInstallFromUrl: () => void;
  retry: Record<PluginScope, () => void>;
};

export type PluginsView = {
  /** The scope switch's words, each with its set's count once it's read. */
  scopes: Record<PluginScope, string>;
  /** What the filter left, said after typing pauses. */
  status: string;
  types: { value: string; label: string }[];
  body: Child;
};

const link = (to: string, label: string) => h("a", { class: "hv-button hv-button--primary", href: to }, h("span", { class: "hv-button-body" }, label));

/**
 * Integrations › Plugins: installed plugins and the registry under one
 * search, whose scope switch counts each set's matches. DECISION (extension:
 * no Figma frame): the core rows and the registry's cards.
 */
export function pluginsView(s: PluginsState): PluginsView {
  const { scope, installed, catalogue, query, type, sort, at, onChange } = s;
  const plugins = installed.status === "ready" ? installed.data.plugins : [];
  const listed = catalogue.status === "ready" ? catalogue.data : [];
  const installedReady = installed.status === "ready";
  const registryReady = catalogue.status === "ready";
  const isInstalled = installedFrom(plugins);
  const found = searchPlugins(plugins, listed, query, type);
  const otherTypes = type ? searchPlugins(plugins, listed, query) : found;
  const everything = searchPlugins(plugins, listed, "");
  const searching = query.trim() !== "";
  const quoted = `“${query.trim()}”`;
  const kind = type ? `${type} plugin` : "plugin";
  const count = (ready: boolean, n: number) => (ready ? ` ${n}` : "");
  const installFromUrl = () => button({ onclick: s.onInstallFromUrl }, "Install from URL");
  const installedRows = sortInstalled(found.installed, sort);
  const registryCards = sortRegistry(found.registry, isInstalled);
  const filtering = searching || type !== "";
  const needing = plugins.filter((p) => attention(p).length > 0).length;
  const status =
    scope === "installed"
      ? filtering && installedReady
        ? `${installedRows.length} of ${plugins.length} installed`
        : needing > 0
          ? `${plugins.length} installed, ${needing} ${needing === 1 ? "needs" : "need"} attention`
          : ""
      : filtering && registryReady
        ? `${registryCards.length} of ${everything.registry.length} in the registry`
        : "";

  const unfilter = (hidden: number): Child =>
    type
      ? hidden || !searching
        ? button({ onclick: () => onChange({ type: "" }) }, "Show all types")
        : button({ onclick: () => onChange({ q: "", type: "" }) }, "Clear filters")
      : null;

  const empty = (title: string, body: Child[], action: Child) => {
    const state = emptyState(title, ...body.filter(Boolean));
    state.append(h("div", { class: "hv-state-action" }, action));
    return state;
  };
  const inline = (...actions: Child[]) => h("span", { class: "hv-inline" }, actions);

  const installedBody = (): Child => {
    if (installed.status === "loading") return skeleton("Loading plugins…", 3);
    if (installed.status === "error") return failed("plugins", installed, s.retry.installed);
    if (plugins.length === 0) {
      return empty("No plugins installed", [h("p", null, "Plugins add libraries for scripts, interpreters for other languages, and sign-in providers.")], link(at("registry"), "Browse the registry"));
    }
    if (installedRows.length === 0) {
      const hidden = type ? otherTypes.installed : [];
      return empty(
        searching ? `No installed ${kind} matches ${quoted}` : `No ${type} plugins installed`,
        [
          hidden.length > 0 && h("p", null, `In other types: ${listNames(hidden)}.`),
          searching && registryReady && (found.installable.length > 0 ? h("p", null, `In the registry: ${listNames(found.installable)}.`) : hidden.length > 0 ? null : h("p", null, "Not in the registry either.")),
        ],
        inline(
          searching && (!registryReady || found.installable.length > 0) && link(at("registry"), `Search the registry for ${quoted}`),
          unfilter(hidden.length) ?? button({ onclick: () => onChange({ q: "" }) }, "Clear search"),
        ),
      );
    }
    return h(
      "ul",
      { class: "hv-rows", "data-wide": "grid", "aria-label": "Installed plugins" },
      installedRows.map((p) =>
        h(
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
                  h("a", { class: "hv-row-link", href: `${s.basePath}${corePaths.plugin(p.id)}` }, p.name),
                  h("span", { class: "hv-row-kicker hv-mono" }, p.namespace ?? p.id),
                ),
                h("span", { class: "hv-inline" }, attention(p).map((a) => badge(a, a === "Update available" ? "accent" : a === "Update needs consent" ? "warning" : "danger")), badge(p.type)),
              ),
              h("dl", { class: "hv-facts" }, fact("version", p.version), p.description && fact("does", p.description, true)),
            ),
            h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→"),
          ),
        ),
      ),
    );
  };

  const registryBody = (): Child => {
    if (catalogue.status === "loading") return skeleton("Loading the registry…", 3);
    if (catalogue.status === "error") return failed("the registry", catalogue, s.retry.registry);
    if (everything.registry.length === 0) return empty("The registry lists no plugins", [], installFromUrl());
    if (registryCards.length === 0) {
      const hidden = type ? otherTypes.registry : [];
      return empty(
        searching ? `No ${kind} in the registry matches ${quoted}` : `The registry lists no ${type} plugins`,
        [
          hidden.length > 0 && h("p", null, `In other types: ${listNames(hidden)}.`),
          searching && found.unlisted.length > 0 && h("p", null, `Installed, but not in the registry: ${listNames(found.unlisted)}.`),
        ],
        inline(
          searching && found.unlisted.length > 0 && link(at("installed"), `Search installed plugins for ${quoted}`),
          unfilter(hidden.length),
          searching && hidden.length === 0 && installFromUrl(),
        ),
      );
    }
    // Trezy (Dec 2): a grid of small cards, "Install" at each card's foot.
    return h(
      "ul",
      { class: "hv-cards", "aria-label": "Registry plugins" },
      registryCards.map((p) => {
        const mine = isInstalled(p);
        const to = mine ? `${s.basePath}${corePaths.plugin(p.id)}` : p.publisherDid ? `${s.basePath}${corePaths.pluginInstall(p.publisherDid, p.id)}` : null;
        return h(
          "li",
          { "data-key": registryKey(p.publisherDid, p.id) },
          h(
            "article",
            { class: "hv-row hv-card" },
            h(
              "div",
              { class: "hv-row-main" },
              h(
                "div",
                { class: "hv-card-badges" },
                mine && badge("installed", "success"),
                p.official && badge("official", "accent"),
                p.lifecycleState === "deprecated" && badge("deprecated", "warning"),
                badge(p.type),
              ),
              h("h2", { class: "hv-row-title" }, to ? h("a", { class: "hv-row-link", href: to }, p.name) : p.name, h("span", { class: "hv-row-kicker hv-mono" }, p.latestVersion ?? "no latest release")),
              h("p", { class: "hv-sub" }, p.description ?? "No description."),
              to && h("span", { class: "hv-card-foot", "aria-hidden": "true" }, `${mine ? "Open" : "Install"} →`),
            ),
          ),
        );
      }),
    );
  };

  return {
    scopes: { installed: `Installed${count(installedReady, found.installed.length)}`, registry: `Registry${count(registryReady, found.registry.length)}` },
    status,
    types: typeOptions(scope === "installed" ? everything.installed.map((p) => p.type) : everything.registry.map((p) => p.type)),
    body: scope === "installed" ? installedBody() : registryBody(),
  };
}
