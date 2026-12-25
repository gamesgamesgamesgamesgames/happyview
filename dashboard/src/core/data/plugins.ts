/** Plugins (GET /admin/plugins and the registry catalogue), as HappyUI uses them. */

export type CapabilityRisk = "low" | "medium" | "high" | "critical" | (string & {});
export type Capability = {
  name: string;
  risk: CapabilityRisk;
  description: string;
  /** For a record-script capability, the collections its script covers. */
  collections?: string[];
  /** For network:request, the hosts the manifest lets it reach. */
  hosts?: string[];
};
export type CapabilityReport = { declared: Capability[]; requiredByImports: Capability[]; undeclared: string[] };
export type LifecycleState = "active" | "deprecated" | "unavailable" | "retired" | (string & {});
export type SecretDefinition = { key: string; name: string; description: string | null };

/** A lexicon a plugin ships, and what installing it does here: adds it, already owns it, or leaves it to the source that holds it. */
export type ShippedLexicon = { id: string; type: string | null; status: "adds" | "owned" | "held_elsewhere"; indexes: boolean; backfills: boolean };

/** What becomes of a lexicon a removed plugin installed: kept as the operator's own, or removed with its records. */
export type LexiconDisposal = "keep" | "remove";

/** What an install or reload agrees to. HappyView refuses one that leaves out anything the plugin declares or ships. */
export type Acceptance = { capabilities: string[]; collections: Record<string, string[]>; hosts: string[]; lexicons: string[] };

export type PluginRelease = {
  version: string;
  publishedAt: string | null;
  /** The version's changelog, markdown as the publisher wrote it (shown as text). */
  notes: string | null;
  state: LifecycleState;
  reason: string | null;
  installable: boolean;
};

export type InstalledPlugin = {
  id: string;
  name: string;
  version: string;
  description: string | null;
  iconUrl: string | null;
  bannerUrl: string | null;
  type: "auth" | "interpreter" | "library" | (string & {});
  namespace: string | null;
  source: string;
  url: string | null;
  sha256: string | null;
  /** Whether it's running. One that isn't is summarized from what it was last accepted with. */
  loaded: boolean;
  /** What its manifest asked beyond the operator's consent when it loaded, left out until a reload accepts it. */
  beyondConsent: string[];
  /** The collections whose record events its own script hears before the operator's. */
  recordScripts: string[];
  requiredSecrets: SecretDefinition[];
  secretsConfigured: boolean;
  loadedAt: string | null;
  updateAvailable: boolean;
  latestVersion: string | null;
  latestInstallable: boolean;
  pendingReleases: PluginRelease[];
  registry: {
    did: string | null;
    name: string | null;
    channel: string | null;
    installedState: LifecycleState | null;
    installedReason: string | null;
    channelState: LifecycleState | null;
    unresolved: boolean;
  } | null;
  dependencies: { id: string; version: string }[];
  allowedHosts: string[];
  capabilities: CapabilityReport;
  /** The lexicons it installed and still owns. Removing it asks what to do with each. */
  lexicons: string[];
  /** Lexicons it installed and no longer ships, in use until the operator keeps or removes each. */
  droppedLexicons: string[];
  /** Every lexicon it ships, and where each stands here. */
  shippedLexicons: ShippedLexicon[];
  /** Hooks it declares, each implemented by a `hook:<plugin>/<name>` script. */
  hooks: PluginHook[];
};

export type PluginHook = { name: string; description: string | null };

/** A setting a plugin's manifest declares: its type, and the default it reads when the operator sets none. */
export type PluginSettingDefinition = { key: string; name: string; description: string | null } & (
  | { type: "string"; default: string | null }
  | { type: "bool"; default: boolean | null }
  | { type: "number"; default: number | null; min: number | null; max: number | null }
  | { type: "list"; default: string[] | null }
  | { type: "enum"; options: string[]; default: string | null }
);

/** A plugin's declared settings, and only the values the operator set. */
export type PluginSettings = { definitions: PluginSettingDefinition[]; stored: Record<string, unknown> };

export type CataloguePlugin = {
  /** The project name; with `publisherDid`, what an install names. */
  id: string;
  publisherDid: string | null;
  name: string;
  description: string | null;
  type: string;
  latestVersion: string | null;
  channels: Record<string, { version: string; state: LifecycleState; installable: boolean }>;
  lifecycleState: LifecycleState;
  official: boolean;
  releases: PluginRelease[];
  sections: { description?: string; installation?: string; security?: string };
};

export type PluginPreview = {
  id: string;
  name: string;
  version: string;
  description: string | null;
  type: string;
  namespace: string | null;
  requiredSecrets: SecretDefinition[];
  dependencies: { id: string; version: string }[];
  allowedHosts: string[];
  capabilities: CapabilityReport;
  lexicons: ShippedLexicon[];
  sha256: string;
  /** Sent back with the install or reload made from this preview; null from a HappyView that doesn't answer one. */
  previewDigest: string | null;
  registry?: { did: string; name: string; channel: string | null; version: string; state: LifecycleState };
};

/** Where a plugin comes from: a manifest URL, or a registry project's channel or version. */
export type PluginOrigin =
  | { url: string; sha256?: string }
  | { registry: { did: string; name: string; channel?: string; version?: string; expectedVersion?: string } };

/** What an installed plugin needs from its operator, worst first. */
export function attention(p: InstalledPlugin): string[] {
  const out: string[] = [];
  if (!p.loaded) out.push("Not loaded");
  if (p.registry?.installedState === "retired") out.push("Retired version");
  if (p.requiredSecrets.length > 0 && !p.secretsConfigured) out.push("Needs configuration");
  if (p.updateAvailable && p.latestInstallable) out.push("Update available");
  if (p.loaded && p.beyondConsent.length > 0) out.push("Update needs consent");
  return out;
}

const RISK_ORDER: Record<string, number> = { critical: 0, high: 1, medium: 2, low: 3 };

/** Every capability a plugin asks for, worst risk first, without repeats. */
export function capabilitiesByRisk(report: CapabilityReport): Capability[] {
  const seen = new Map<string, Capability>();
  for (const c of [...report.declared, ...report.requiredByImports]) if (!seen.has(c.name)) seen.set(c.name, c);
  return [...seen.values()].sort((a, b) => (RISK_ORDER[a.risk] ?? 4) - (RISK_ORDER[b.risk] ?? 4) || a.name.localeCompare(b.name));
}

/**
 * What `next` asks for that `previous` didn't: a capability it lacked, or one
 * whose script now covers more collections, carrying only those. An update
 * needs consent to these. New hosts are a host change (`hostChange`).
 */
export function newCapabilities(previous: CapabilityReport, next: CapabilityReport): Capability[] {
  const had = new Map(capabilitiesByRisk(previous).map((c) => [c.name, new Set(c.collections ?? [])]));
  return capabilitiesByRisk(next).flatMap((c) => {
    const covered = had.get(c.name);
    if (!covered) return [c];
    const collections = (c.collections ?? []).filter((x) => !covered.has(x));
    return collections.length ? [{ ...c, collections }] : [];
  });
}

/** What `next` ships that `installed` doesn't. */
export const newLexicons = (installed: readonly ShippedLexicon[], next: readonly ShippedLexicon[]): ShippedLexicon[] => {
  const held = new Set(installed.map((l) => l.id));
  return next.filter((l) => !held.has(l.id));
};

/** Every lexicon removing `plugin` has to say what becomes of: the ones it owns, then the ones it dropped. */
export const installedLexicons = (plugin: Pick<InstalledPlugin, "lexicons" | "droppedLexicons">): string[] => [...new Set([...plugin.lexicons, ...plugin.droppedLexicons])];

/** An acceptance of everything `report` declares and `lexicons` ships, as the consent showed it. */
export function acceptance(report: CapabilityReport, lexicons: ShippedLexicon[]): Acceptance {
  const caps = capabilitiesByRisk(report);
  return {
    capabilities: caps.map((c) => c.name),
    collections: Object.fromEntries(caps.filter((c) => c.collections?.length).map((c) => [c.name, c.collections!])),
    hosts: caps.flatMap((c) => c.hosts ?? []),
    lexicons: lexicons.map((l) => l.id),
  };
}

/**
 * The manifest hosts a network capability reaches, for a consent. Only
 * network:request uses them: network:request:defined reaches the hosts the
 * operator sets, as its own description says, so the manifest's aren't shown.
 */
export function capabilityHosts(name: string, allowedHosts: string[]): string | null {
  return name === "network:request" && allowedHosts.length ? `Hosts: ${allowedHosts.join(", ")}` : null;
}

export type HostChange = { added: string[]; removed: string[] };

const declares = (report: CapabilityReport, name: string) => capabilitiesByRisk(report).some((c) => c.name === name);

/**
 * How the hosts a plugin reaches change with a new manifest: only where both
 * use the manifest's hosts (network:request). A plugin newly asking for it
 * shows its hosts as a new permission instead.
 */
export function hostChange(installed: Pick<InstalledPlugin, "allowedHosts" | "capabilities">, next: Pick<PluginPreview, "allowedHosts" | "capabilities">): HostChange | null {
  if (!declares(installed.capabilities, "network:request") || !declares(next.capabilities, "network:request")) return null;
  const before = new Set(installed.allowedHosts);
  const after = new Set(next.allowedHosts);
  const added = [...after].filter((h) => !before.has(h)).sort();
  const removed = [...before].filter((h) => !after.has(h)).sort();
  return added.length || removed.length ? { added, removed } : null;
}

/** A manifest URL is http or https; anything else isn't fetched. */
export function manifestUrlProblem(url: string): string | null {
  try {
    const parsed = new URL(url.trim());
    return parsed.protocol === "https:" || parsed.protocol === "http:" ? null : "Needs to be an http or https URL.";
  } catch {
    return "Needs to be an http or https URL.";
  }
}

// Wire shapes and their mapping.

type WireCap = { name: string; risk: string; description: string; collections?: string[]; hosts?: string[] };
type WireShipped = { id: string; lexicon_type: string | null; status: ShippedLexicon["status"]; indexes: boolean; backfills: boolean };
type WireReport = { declared?: WireCap[]; required_by_imports?: WireCap[]; undeclared?: string[] };
type WireRelease = { version: string; published_at: string | null; body: string | null; state: string; reason: string | null; installable: boolean };
export type WirePlugin = {
  id: string;
  name: string;
  version: string;
  description?: string | null;
  icon_url?: string | null;
  banner_url?: string | null;
  plugin_type: string;
  namespace?: string | null;
  source?: string;
  url?: string | null;
  sha256?: string | null;
  loaded?: boolean;
  beyond_consent?: string[];
  record_scripts?: string[];
  required_secrets?: { key: string; name: string; description: string | null }[];
  secrets_configured?: boolean;
  loaded_at?: string | null;
  update_available?: boolean;
  latest_version?: string | null;
  latest_version_installable?: boolean;
  pending_releases?: WireRelease[];
  registry?: {
    did: string | null;
    name: string | null;
    channel: string | null;
    installed_state: string | null;
    installed_reason: string | null;
    channel_state: string | null;
    unresolved: boolean;
  } | null;
  dependencies?: { id: string; version: string }[];
  allowed_hosts?: string[];
  capabilities?: WireReport;
  lexicons?: string[];
  dropped_lexicons?: string[];
  shipped_lexicons?: WireShipped[];
  hooks?: { name: string; description?: string | null }[];
};

export const toReport = (r: WireReport | undefined): CapabilityReport => ({
  declared: r?.declared ?? [],
  requiredByImports: r?.required_by_imports ?? [],
  undeclared: r?.undeclared ?? [],
});

const toShipped = (l: WireShipped): ShippedLexicon => ({ id: l.id, type: l.lexicon_type, status: l.status, indexes: l.indexes, backfills: l.backfills });

export const toRelease = (r: WireRelease): PluginRelease => ({
  version: r.version,
  publishedAt: r.published_at,
  notes: r.body,
  state: r.state,
  reason: r.reason,
  installable: r.installable,
});

export function toInstalled(p: WirePlugin): InstalledPlugin {
  return {
    id: p.id,
    name: p.name,
    version: p.version,
    description: p.description ?? null,
    iconUrl: p.icon_url ?? null,
    bannerUrl: p.banner_url ?? null,
    type: p.plugin_type,
    namespace: p.namespace ?? null,
    source: p.source ?? "url",
    url: p.url ?? null,
    sha256: p.sha256 ?? null,
    loaded: p.loaded ?? true,
    beyondConsent: p.beyond_consent ?? [],
    recordScripts: p.record_scripts ?? [],
    requiredSecrets: p.required_secrets ?? [],
    secretsConfigured: p.secrets_configured ?? true,
    loadedAt: p.loaded_at ?? null,
    updateAvailable: p.update_available ?? false,
    latestVersion: p.latest_version ?? null,
    latestInstallable: p.latest_version_installable ?? true,
    pendingReleases: (p.pending_releases ?? []).map(toRelease),
    registry: p.registry
      ? {
          did: p.registry.did,
          name: p.registry.name,
          channel: p.registry.channel,
          installedState: p.registry.installed_state,
          installedReason: p.registry.installed_reason,
          channelState: p.registry.channel_state,
          unresolved: p.registry.unresolved,
        }
      : null,
    dependencies: p.dependencies ?? [],
    allowedHosts: p.allowed_hosts ?? [],
    capabilities: toReport(p.capabilities),
    lexicons: p.lexicons ?? [],
    droppedLexicons: p.dropped_lexicons ?? [],
    shippedLexicons: (p.shipped_lexicons ?? []).map(toShipped),
    hooks: (p.hooks ?? []).map((h) => ({ name: h.name, description: h.description ?? null })),
  };
}

export type WireCatalogue = {
  id: string;
  publisher_did: string | null;
  name: string;
  description: string | null;
  plugin_type: string;
  latest_version: string | null;
  channels?: Record<string, { version: string; state: string; installable: boolean }>;
  lifecycle_state: string;
  official: boolean;
  releases?: WireRelease[];
  sections?: { description?: string; installation?: string; security?: string };
};

export const toCatalogue = (p: WireCatalogue): CataloguePlugin => ({
  id: p.id,
  publisherDid: p.publisher_did,
  name: p.name,
  description: p.description,
  type: p.plugin_type,
  latestVersion: p.latest_version,
  channels: Object.fromEntries(Object.entries(p.channels ?? {}).map(([k, c]) => [k, { version: c.version, state: c.state, installable: c.installable }])),
  lifecycleState: p.lifecycle_state,
  official: p.official,
  releases: (p.releases ?? []).map(toRelease),
  sections: p.sections ?? {},
});

export type WirePreview = {
  id: string;
  name: string;
  version: string;
  description?: string | null;
  plugin_type: string;
  namespace?: string | null;
  required_secrets?: { key: string; name: string; description: string | null }[];
  dependencies?: { id: string; version: string }[];
  allowed_hosts?: string[];
  capabilities?: WireReport;
  lexicons?: WireShipped[];
  sha256: string;
  preview_digest?: string;
  registry?: { did: string; name: string; channel: string | null; version: string; state: string };
};

export const toPreview = (p: WirePreview): PluginPreview => ({
  id: p.id,
  name: p.name,
  version: p.version,
  description: p.description ?? null,
  type: p.plugin_type,
  namespace: p.namespace ?? null,
  requiredSecrets: p.required_secrets ?? [],
  dependencies: p.dependencies ?? [],
  allowedHosts: p.allowed_hosts ?? [],
  capabilities: toReport(p.capabilities),
  lexicons: (p.lexicons ?? []).map(toShipped),
  sha256: p.sha256,
  previewDigest: p.preview_digest ?? null,
  registry: p.registry,
});

/** The consent an install or reload sends. */
export const acceptanceBody = (a: Acceptance) => ({
  accepted_capabilities: a.capabilities,
  accepted_collections: a.collections,
  accepted_hosts: a.hosts,
  accepted_lexicons: a.lexicons,
});

/** The preview an install or reload names, which HappyView refuses it for if the plugin changed since. */
export const previewedBody = (digest: string | null | undefined) => (digest ? { preview_digest: digest } : {});

/** The body an install or reload sends for an origin. */
/** `keep_lexicons` and `remove_lexicons`, each a comma-separated list. */
export function disposalQuery(lexicons: Record<string, LexiconDisposal>): URLSearchParams {
  const query = new URLSearchParams();
  for (const disposal of ["keep", "remove"] as const) {
    const ids = Object.keys(lexicons).filter((l) => lexicons[l] === disposal);
    if (ids.length) query.set(`${disposal}_lexicons`, ids.join(","));
  }
  return query;
}

export function originBody(origin: PluginOrigin): Record<string, unknown> {
  if ("url" in origin) return { url: origin.url, ...(origin.sha256 ? { sha256: origin.sha256 } : {}) };
  const r = origin.registry;
  return {
    registry: {
      did: r.did,
      name: r.name,
      ...(r.channel ? { channel: r.channel } : {}),
      ...(r.version ? { version: r.version } : {}),
      ...(r.expectedVersion ? { expected_version: r.expectedVersion } : {}),
    },
  };
}

/**
 * The channel a release belongs to, by its pre-release tag: `1.0.0-beta.2`
 * is beta's, `1.0.0` latest's (the registry lists releases without one).
 */
export function channelOfVersion(version: string): string {
  const tag = /^\d+\.\d+\.\d+-([a-z]+)/i.exec(version)?.[1]?.toLowerCase();
  return tag ?? "latest";
}

/**
 * A plugin's releases by channel (Trezy, Dec 3), in the project's channel
 * order (latest first), then any others; newest first within each.
 */
export function releasesByChannel(project: Pick<CataloguePlugin, "channels" | "releases">): { channel: string; current?: string; releases: PluginRelease[] }[] {
  const groups = new Map<string, PluginRelease[]>();
  for (const r of project.releases) groups.set(channelOfVersion(r.version), [...(groups.get(channelOfVersion(r.version)) ?? []), r]);
  const order = [...new Set(["latest", ...Object.keys(project.channels), ...groups.keys()])].filter((c) => groups.has(c));
  const newest = (a: PluginRelease, b: PluginRelease) =>
    (b.publishedAt ? Date.parse(b.publishedAt) : -Infinity) - (a.publishedAt ? Date.parse(a.publishedAt) : -Infinity) || b.version.localeCompare(a.version, undefined, { numeric: true });
  return order.map((channel) => ({ channel, current: project.channels[channel]?.version, releases: [...groups.get(channel)!].sort(newest) }));
}

export type WireSetting = { key: string; name: string; description?: string | null; type: string; default?: unknown; min?: number | null; max?: number | null; options?: string[] };

const strings = (value: unknown): string[] | null => (Array.isArray(value) ? value.filter((v): v is string => typeof v === "string") : null);

/** A declared setting, or null for a type this dashboard doesn't know. */
export function toSetting(w: WireSetting): PluginSettingDefinition | null {
  const base = { key: w.key, name: w.name, description: w.description ?? null };
  const d = w.default;
  switch (w.type) {
    case "string":
      return { ...base, type: "string", default: typeof d === "string" ? d : null };
    case "bool":
      return { ...base, type: "bool", default: typeof d === "boolean" ? d : null };
    case "number":
      return { ...base, type: "number", default: typeof d === "number" ? d : null, min: w.min ?? null, max: w.max ?? null };
    case "list":
      return { ...base, type: "list", default: strings(d) };
    case "enum":
      return { ...base, type: "enum", options: w.options ?? [], default: typeof d === "string" ? d : null };
    default:
      return null;
  }
}

export const toSettings = (w: { definitions?: WireSetting[]; stored?: Record<string, unknown> }): PluginSettings => ({
  definitions: (w.definitions ?? []).map(toSetting).filter((d): d is PluginSettingDefinition => d !== null),
  stored: w.stored ?? {},
});
