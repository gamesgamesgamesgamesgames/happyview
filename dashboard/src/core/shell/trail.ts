import { API_TAB_LABELS, corePaths, resolveCoreRoute, SCRIPTS_TAB_LABELS, SERVICE_IDENTITY_TAB_LABELS, type CoreRoute } from "../routes";
import { GENERAL_TAB_LABELS } from "../screens/general/settings";
import { OBSERVABILITY_TAB_LABELS } from "../screens/observability/health";
import { SPACE_TAB_LABELS } from "../screens/spaces/spaceIdentity";

/** One step of the top bar's breadcrumb. `mono` sets an identifier (an NSID, an id) in the code face. */
export type Crumb = { label: string; to?: string; mono?: boolean };

/** Where a core page sits: "Lexicons / games.example.getGame" (review: by full NSID, not by segment). */
export function trail(route: CoreRoute, basePath: string): Crumb[] {
  const at = (path: string) => `${basePath}${path}`;
  const lexicons = { label: "Lexicons", to: at(corePaths.lexicons()) };
  const scripts = { label: "Scripts", to: at(corePaths.scripts()) };
  const plugins = { label: "Plugins", to: at(corePaths.plugins()) };
  const mono = (label: string, to?: string): Crumb => ({ label, mono: true, ...(to ? { to } : {}) });
  switch (route.screen) {
    case "lexicons":
      return [{ label: "Lexicons" }];
    case "new-lexicon":
      return [lexicons, { label: "Add lexicon" }];
    case "new-network-lexicon":
      return [lexicons, { label: "Add network lexicon" }];
    case "lexicon":
      return [lexicons, mono(route.nsid)];
    case "record":
      return [lexicons, mono(route.nsid, at(corePaths.lexicon(route.nsid, "records"))), mono(route.rkey)];
    case "scripts":
      return route.tab === "list" ? [{ label: "Scripts" }] : [scripts, { label: SCRIPTS_TAB_LABELS[route.tab] }];
    case "dead-letter":
      return [scripts, { label: SCRIPTS_TAB_LABELS["dead-letters"], to: at(corePaths.scriptsTab("dead-letters")) }, mono(route.id)];
    case "script":
      return [scripts, mono(route.id)];
    case "new-script":
      return [scripts, { label: "Add script" }];
    case "script-edit":
      return [scripts, mono(route.id, at(corePaths.script(route.id))), { label: "Edit" }];
    case "jobs":
      return [{ label: "Jobs" }];
    case "job":
      return [{ label: "Jobs", to: at(corePaths.jobs()) }, mono(route.id.slice(0, 8))];
    case "schedules":
      return [{ label: "Jobs", to: at(corePaths.jobs()) }, { label: "Schedules" }];
    case "schedule":
      return [{ label: "Jobs", to: at(corePaths.jobs()) }, { label: "Schedules", to: at(corePaths.schedules()) }, mono(route.id)];
    case "observability":
      return route.tab === "pipeline"
        ? [{ label: "Observability" }]
        : [{ label: "Observability", to: at(corePaths.observability()) }, { label: OBSERVABILITY_TAB_LABELS[route.tab] }];
    case "api":
      return [{ label: "API", to: at(corePaths.api()) }, { label: API_TAB_LABELS[route.tab] }];
    case "team":
      return [{ label: "Team" }];
    case "labelers":
      return [{ label: "Labelers" }];
    case "plugins":
      return [{ label: "Plugins" }];
    case "plugin-catalogue":
      return [plugins, { label: "Registry" }];
    case "plugin-install":
      return [plugins, { label: "Registry", to: at(corePaths.pluginCatalogue()) }, mono(route.name)];
    case "plugin-install-url":
      return [plugins, { label: "Registry", to: at(corePaths.pluginCatalogue()) }, { label: "From a URL" }];
    case "plugin":
      return [plugins, mono(route.id)];
    case "publishing":
      return [{ label: "Lexicon Publishing" }];
    case "spaces":
      return [{ label: "Spaces" }];
    case "space": {
      const spaces = { label: "Spaces", to: at(corePaths.spaces()) };
      return route.tab === "overview"
        ? [spaces, mono(route.id.slice(0, 8))]
        : [spaces, mono(route.id.slice(0, 8), at(corePaths.space(route.id))), { label: SPACE_TAB_LABELS[route.tab] }];
    }
    case "space-account":
      return [{ label: "Spaces", to: at(corePaths.spaces()) }, mono(route.did)];
    case "service-identity":
      return route.tab === "identity"
        ? [{ label: "Service Identity" }]
        : [{ label: "Service Identity", to: at(corePaths.serviceIdentity()) }, { label: SERVICE_IDENTITY_TAB_LABELS[route.tab] }];
    case "linked-repos":
      return [{ label: "Linked Repos" }];
    case "general":
      return route.tab === "settings" ? [{ label: "General" }] : [{ label: "General", to: at(corePaths.general()) }, { label: GENERAL_TAB_LABELS[route.tab] }];
    case "analytics":
      return [{ label: "Analytics" }];
    case "overview":
      return [{ label: "Overview" }];
    case "redirect":
    case "not-found":
      return [{ label: "Not found" }];
  }
}

export const coreTrail = (relative: string, basePath: string): Crumb[] => trail(resolveCoreRoute(relative), basePath);

/** A document title from the breadcrumb: the page first, the product last. */
export function documentTitle(crumbs: readonly Crumb[], product: string, skip?: string): string {
  const words = crumbs.map((c) => c.label.trim()).filter(Boolean);
  const named = words.length > 1 && words[0] === skip ? words.slice(1) : words;
  return [...named.reverse(), product].join(" · ");
}
