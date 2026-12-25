/**
 * The core screens' paths, relative to wherever the host mounts them.
 *
 * Kept apart from the screens so the mapping can be tested without
 * rendering, as the dashboard's own routes.ts is.
 */

/**
 * A lexicon's tabs (Trezy's architecture: Scripts / Records / Publishing,
 * plus its own settings). DECISION: Details is the default view, and the
 * editor is an action ("Edit JSON"), a page of its own rather than a tab.
 */
export type LexiconTab = "details" | "json" | "scripts" | "records" | "publishing" | "settings";

export const LEXICON_TABS: LexiconTab[] = ["details", "json", "scripts", "records", "publishing", "settings"];

/** Scripts and its sub-pages (ENV Vars, Dead Letters, Performance). */
export type ScriptsTab = "list" | "env" | "dead-letters" | "performance";
const SCRIPTS_TABS = new Set(["env", "dead-letters", "performance"]);

/** A space's tabs: what it holds, its records, its DID, and where it's hosted. */
export type SpaceTab = "overview" | "records" | "identity" | "hosting";
const SPACE_TABS = new Set<string>(["records", "identity", "hosting"]);

/** Service Identity and its sub-pages (the identity, OAuth keys, instance domains). */
export type ServiceIdentityTab = "identity" | "oauth-keys" | "domains";
const SERVICE_IDENTITY_TABS = new Set<string>(["oauth-keys", "domains"]);

/** Observability and its sub-pages (events, database, record compression, Jetstream). */
export type ObservabilityTab = "pipeline" | "events" | "database" | "compression" | "jetstream";
const OBSERVABILITY_TABS = new Set<string>(["events", "database", "compression", "jetstream"]);

/** Settings › General and its sub-pages (instance settings, feature flags). */
export type GeneralTab = "settings" | "feature-flags";
const GENERAL_TABS = new Set<string>(["feature-flags"]);

/** API and its sub-pages (Clients, Keys, XRPC Proxy). */
export type ApiTab = "clients" | "keys" | "xrpc-proxy";
const API_TABS = new Set<string>(["clients", "keys", "xrpc-proxy"]);

export type CoreRoute =
  | { screen: "lexicons" }
  | { screen: "new-lexicon" }
  /** Add a lexicon its authority publishes, by NSID. */
  | { screen: "new-network-lexicon" }
  | { screen: "lexicon"; nsid: string; tab: LexiconTab }
  | { screen: "record"; nsid: string; did: string; rkey: string }
  | { screen: "scripts"; tab: ScriptsTab }
  | { screen: "dead-letter"; id: string }
  | { screen: "script"; id: string }
  /** A new script; `id` prefills the trigger and lexicon (from a handler slot). */
  | { screen: "new-script"; id?: string }
  | { screen: "script-edit"; id: string }
  | { screen: "jobs" }
  | { screen: "job"; id: string }
  | { screen: "schedules" }
  | { screen: "schedule"; id: string }
  | { screen: "observability"; tab: ObservabilityTab }
  | { screen: "team" }
  | { screen: "spaces" }
  | { screen: "space"; id: string; tab: SpaceTab }
  | { screen: "space-account"; did: string }
  | { screen: "service-identity"; tab: ServiceIdentityTab }
  | { screen: "linked-repos" }
  | { screen: "general"; tab: GeneralTab }
  | { screen: "analytics" }
  | { screen: "labelers" }
  | { screen: "plugins" }
  | { screen: "plugin-catalogue" }
  | { screen: "plugin-install"; did: string; name: string }
  | { screen: "plugin-install-url"; manifest: string }
  | { screen: "plugin"; id: string }
  | { screen: "publishing" }
  | { screen: "api"; tab: ApiTab }
  | { screen: "redirect"; to: string }
  /** The instance's root: the host's Overview where it has one, else Lexicons. */
  | { screen: "overview" }
  | { screen: "not-found" };

const decode = (segment: string): string | null => {
  try {
    return decodeURIComponent(segment);
  } catch {
    return null;
  }
};

/**
 * HappyView's old dashboard's addresses under the same mount, and where
 * each went: bookmarks, and links already sent, still land.
 */
const OLD_SETTINGS: Record<string, string> = {
  general: "/general",
  experiments: "/general/feature-flags",
  "api-clients": "/api/clients",
  "api-keys": "/api/keys",
  "xrpc-proxy": "/api/xrpc-proxy",
  database: "/observability/database",
  "env-variables": "/scripts/env",
  labelers: "/labelers",
  "lexicon-publishing": "/publishing",
  "linked-repos": "/linked-repos",
  "oauth-keys": "/service-identity/oauth-keys",
  "service-identity": "/service-identity",
  telemetry: "/telemetry",
  users: "/team",
};
const OLD_PAGES: Record<string, string> = { users: "/team", backfill: "/jobs", "dead-letters": "/scripts/dead-letters", events: "/observability/events" };

function oldAddress(parts: string[]): string | null {
  const [section, a, ...rest] = parts;
  if (section !== "settings") return parts.length === 1 ? (OLD_PAGES[section!] ?? null) : null;
  if (!a) return "/general";
  // Plugins and scripts kept their paths below the section.
  if (a === "plugins" || a === "scripts") return `/${[a, ...rest].map(enc).join("/")}`;
  return rest.length === 0 ? (OLD_SETTINGS[a] ?? null) : null;
}

/** Resolve a path under the mount point (`/lexicons/…`, not `/v3/lexicons/…`). */
export function resolveCoreRoute(relative: string): CoreRoute {
  const parts = relative.split("/").filter(Boolean).map(decode);
  if (parts.some((part) => part === null)) return { screen: "not-found" };
  const [section, a, b, c, d] = parts as string[];

  if (!section) return { screen: "overview" };
  const moved = oldAddress(parts as string[]);
  if (moved) return { screen: "redirect", to: moved };

  if (section === "lexicons") {
    if (!a) return { screen: "lexicons" };
    if (a === "new" && !b) return { screen: "new-lexicon" };
    // "new" isn't an NSID (it has no dots), so this can't be a lexicon's tab.
    if (a === "new" && b === "network" && !c) return { screen: "new-network-lexicon" };
    if (!b) return { screen: "lexicon", nsid: a, tab: "details" };
    if (b === "records" && c && d && parts.length === 5) return { screen: "record", nsid: a, did: c, rkey: d };
    // The JSON is a tab (Trezy, Dec 2), at the editor's old address.
    if (b === "editor" && !c) return { screen: "lexicon", nsid: a, tab: "json" };
    if (b === "json" && !c) return { screen: "redirect", to: corePaths.lexicon(a, "json") };
    if (!c && (LEXICON_TABS as string[]).includes(b)) {
      // The default tab has one address, not two.
      if (b === "details") return { screen: "redirect", to: corePaths.lexicon(a) };
      return { screen: "lexicon", nsid: a, tab: b as LexiconTab };
    }
    return { screen: "not-found" };
  }

  if (section === "scripts") {
    if (!a) return { screen: "scripts", tab: "list" };
    // A script id is "<trigger>:<nsid>", so it can't be one of these.
    if (!b && SCRIPTS_TABS.has(a)) return { screen: "scripts", tab: a as ScriptsTab };
    if (a === "dead-letters" && b && !c) return { screen: "dead-letter", id: b };
    if (a === "new" && !c) return b ? { screen: "new-script", id: b } : { screen: "new-script" };
    if (!b) return { screen: "script", id: a };
    if (b === "edit" && !c) return { screen: "script-edit", id: a };
  }

  if (section === "jobs") {
    if (!a) return { screen: "jobs" };
    // A job's id is a UUID, so it can't be "schedules".
    if (a === "schedules") {
      if (!b) return { screen: "schedules" };
      if (!c) return { screen: "schedule", id: b };
    } else if (!b) return { screen: "job", id: a };
  }

  if (section === "observability") {
    // Trezy (Dec 3): Pipeline first, what's wrong now; the event log is a tab of its own.
    if (!a) return { screen: "observability", tab: "pipeline" };
    if (!b && OBSERVABILITY_TABS.has(a)) return { screen: "observability", tab: a as ObservabilityTab };
  }
  if (section === "team" && !a) return { screen: "team" };
  if (section === "spaces") {
    if (!a) return { screen: "spaces" };
    if (a === "accounts" && b && !c) return { screen: "space-account", did: b };
    if (!b) return { screen: "space", id: a, tab: "overview" };
    if (!c && SPACE_TABS.has(b)) return { screen: "space", id: a, tab: b as SpaceTab };
  }
  if (section === "service-identity") {
    if (!a) return { screen: "service-identity", tab: "identity" };
    if (!b && SERVICE_IDENTITY_TABS.has(a)) return { screen: "service-identity", tab: a as ServiceIdentityTab };
  }
  if (section === "linked-repos" && !a) return { screen: "linked-repos" };
  if (section === "general") {
    if (!a) return { screen: "general", tab: "settings" };
    if (!b && GENERAL_TABS.has(a)) return { screen: "general", tab: a as GeneralTab };
  }
  if (section === "analytics" && !a) return { screen: "analytics" };
  if (section === "labelers" && !a) return { screen: "labelers" };
  if (section === "plugins") {
    if (!a) return { screen: "plugins" };
    if (a === "add" && !b) return { screen: "plugin-catalogue" };
    if (a === "add" && b && c && !d) return { screen: "plugin-install", did: b, name: c };
    if (a === "url" && b && !c) return { screen: "plugin-install-url", manifest: b };
    if (!b) return { screen: "plugin", id: a };
  }
  if (section === "publishing" && !a) return { screen: "publishing" };
  if (section === "api") {
    if (!a) return { screen: "redirect", to: corePaths.api("clients") };
    if (!b && API_TABS.has(a)) return { screen: "api", tab: a as ApiTab };
  }

  return { screen: "not-found" };
}

const enc = encodeURIComponent;

/** Paths relative to the mount point. Prefix them with `basePath` (see `useHref`). */
export const corePaths = {
  lexicons: () => "/lexicons",
  newLexicon: () => "/lexicons/new",
  newNetworkLexicon: () => "/lexicons/new/network",
  lexicon: (nsid: string, tab: LexiconTab = "details") =>
    tab === "details" ? `/lexicons/${enc(nsid)}` : tab === "json" ? `/lexicons/${enc(nsid)}/editor` : `/lexicons/${enc(nsid)}/${tab}`,
  editor: (nsid: string) => `/lexicons/${enc(nsid)}/editor`,
  record: (nsid: string, did: string, rkey: string) => `/lexicons/${enc(nsid)}/records/${enc(did)}/${enc(rkey)}`,
  scripts: () => "/scripts",
  script: (id: string) => `/scripts/${enc(id)}`,
  newScript: (id?: string) => (id ? `/scripts/new/${enc(id)}` : "/scripts/new"),
  editScript: (id: string) => `/scripts/${enc(id)}/edit`,
  scriptsTab: (tab: ScriptsTab) => (tab === "list" ? "/scripts" : `/scripts/${tab}`),
  deadLetter: (id: string) => `/scripts/dead-letters/${enc(id)}`,
  jobs: () => "/jobs",
  job: (id: string) => `/jobs/${enc(id)}`,
  schedules: () => "/jobs/schedules",
  schedule: (id: string) => `/jobs/schedules/${enc(id)}`,
  observability: (tab: ObservabilityTab = "pipeline") => (tab === "pipeline" ? "/observability" : `/observability/${tab}`),
  team: () => "/team",
  spaces: () => "/spaces",
  space: (id: string, tab: SpaceTab = "overview") => (tab === "overview" ? `/spaces/${enc(id)}` : `/spaces/${enc(id)}/${tab}`),
  /** The spaces an account is in, and its records across them. */
  spaceAccount: (did: string) => `/spaces/accounts/${enc(did)}`,
  serviceIdentity: (tab: ServiceIdentityTab = "identity") => (tab === "identity" ? "/service-identity" : `/service-identity/${tab}`),
  linkedRepos: () => "/linked-repos",
  general: (tab: GeneralTab = "settings") => (tab === "settings" ? "/general" : `/general/${tab}`),
  analytics: () => "/analytics",
  labelers: () => "/labelers",
  plugins: () => "/plugins",
  pluginCatalogue: () => "/plugins/add",
  pluginInstall: (did: string, name: string) => `/plugins/add/${enc(did)}/${enc(name)}`,
  pluginInstallUrl: (manifest: string) => `/plugins/url/${enc(manifest)}`,
  plugin: (id: string) => `/plugins/${enc(id)}`,
  publishing: () => "/publishing",
  api: (tab: ApiTab = "clients") => `/api/${tab}`,
} satisfies Record<string, (...args: never[]) => `/${string}`>;

export const SCRIPTS_TAB_LABELS: Record<ScriptsTab, string> = {
  list: "Scripts",
  env: "ENV Vars",
  "dead-letters": "Dead Letters",
  performance: "Performance",
};

export const API_TAB_LABELS: Record<ApiTab, string> = {
  clients: "Clients",
  keys: "Keys",
  "xrpc-proxy": "XRPC Proxy",
};

export const SERVICE_IDENTITY_TAB_LABELS: Record<ServiceIdentityTab, string> = {
  identity: "Identity",
  "oauth-keys": "OAuth Keys",
  domains: "Instance Domains",
};
