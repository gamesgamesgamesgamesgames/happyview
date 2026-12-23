import { attention, releasesByChannel, type Acceptance, type Capability, type CataloguePlugin, type HostChange, type InstalledPlugin } from "../../data/plugins";

export type PluginScope = "installed" | "registry";

/** What one search finds in each set. */
export type PluginSearch = {
  installed: InstalledPlugin[];
  /** The registry's listed plugins (none retired), installed or not. */
  registry: CataloguePlugin[];
  /** Registry matches that aren't installed. */
  installable: CataloguePlugin[];
  /** Installed matches the registry doesn't list: installed from a URL, or a project since retired. */
  unlisted: InstalledPlugin[];
};

export const registryKey = (did: string | null | undefined, id: string) => `${did ?? ""}/${id}`;

/** Installed means this publisher's project, not just the same id. */
export function installedFrom(plugins: readonly InstalledPlugin[]): (p: CataloguePlugin) => boolean {
  const keys = new Set(plugins.map((p) => registryKey(p.registry?.did, p.id)));
  return (p) => keys.has(registryKey(p.publisherDid, p.id));
}

export function searchPlugins(plugins: readonly InstalledPlugin[], catalogue: readonly CataloguePlugin[], query: string, type = ""): PluginSearch {
  const q = query.trim().toLowerCase();
  const hit = (fields: (string | null)[]) => !q || fields.some((v) => (v ?? "").toLowerCase().includes(q));
  const listed = catalogue.filter((p) => p.lifecycleState !== "retired");
  const listedKeys = new Set(listed.map((p) => registryKey(p.publisherDid, p.id)));
  const isInstalled = installedFrom(plugins);
  const installed = plugins.filter((p) => (!type || p.type === type) && hit([p.name, p.id, p.namespace, p.description]));
  const registry = listed.filter((p) => (!type || p.type === type) && hit([p.name, p.id, p.description]));
  return {
    installed,
    registry,
    installable: registry.filter((p) => !isInstalled(p)),
    unlisted: installed.filter((p) => !listedKeys.has(registryKey(p.registry?.did, p.id))),
  };
}

/** "Lua, Steam, and 2 more". */
export function listNames(items: readonly { name: string }[]): string {
  const names = items.slice(0, 3).map((p) => p.name);
  if (items.length > 3) names.push(`${items.length - 3} more`);
  return new Intl.ListFormat("en", { type: "conjunction" }).format(names);
}

export function typeOptions(types: readonly string[]): { value: string; label: string }[] {
  return [{ value: "", label: "All types" }, ...[...new Set(types)].sort().map((t) => ({ value: t, label: t.charAt(0).toUpperCase() + t.slice(1) }))];
}

const SORTS = ["attention", "name", "version"] as const;
export type PluginSort = (typeof SORTS)[number];
export const sortOf = (value: string | null): PluginSort => SORTS.find((s) => s === value) ?? "attention";

export const SORT_OPTIONS: { value: PluginSort; label: string }[] = [
  { value: "attention", label: "Needs attention first" },
  { value: "name", label: "Name" },
  { value: "version", label: "Version" },
];

export function sortInstalled(plugins: readonly InstalledPlugin[], sort: PluginSort): InstalledPlugin[] {
  return [...plugins].sort((a, b) =>
    sort === "attention"
      ? attention(b).length - attention(a).length || a.name.localeCompare(b.name)
      : sort === "version"
        ? a.version.localeCompare(b.version, undefined, { numeric: true })
        : a.name.localeCompare(b.name),
  );
}

/** Not installed first, then by name. */
export function sortRegistry(plugins: readonly CataloguePlugin[], isInstalled: (p: CataloguePlugin) => boolean): CataloguePlugin[] {
  return [...plugins].sort((a, b) => Number(isInstalled(a)) - Number(isInstalled(b)) || a.name.localeCompare(b.name));
}

/** The search's part of a plugins address; a blank value drops its key. */
export type PluginParams = Partial<Record<"q" | "type" | "sort", string>>;

export function pluginQuery(current: URLSearchParams, changes: PluginParams): string {
  const params = new URLSearchParams(current);
  for (const [key, value] of Object.entries(changes)) {
    if (value?.trim()) params.set(key, value);
    else params.delete(key);
  }
  const text = params.toString();
  return text ? `?${text}` : "";
}

/** The channel an install starts on: latest, else the first that installs (a plugin with only a beta, say). */
export function defaultChannel(project: Pick<CataloguePlugin, "channels">): string {
  const order = ["latest", "beta", "alpha"];
  const entries = Object.entries(project.channels).filter(([, c]) => c.installable);
  return order.find((c) => entries.some(([k]) => k === c)) ?? entries[0]?.[0] ?? "latest";
}

/**
 * What an install from the registry will be (review, Dec 3): a channel's
 * current version installs on that channel; any other version pins. The
 * older versions offered are the installable ones no channel points at.
 */
export function installPlan(project: CataloguePlugin | undefined, defaultChannelName: string, version?: string) {
  // Two channels on one version: the default one wins, so an Install from latest stays on latest (review, Dec 3).
  const heads = new Map<string, string>();
  for (const [key, c] of Object.entries(project?.channels ?? {})) {
    if (!heads.has(c.version) || key === defaultChannelName) heads.set(c.version, key);
  }
  const head = version ? heads.get(version) : undefined;
  const older = project
    ? releasesByChannel(project)
        .flatMap((g) => g.releases.map((r) => ({ ...r, channel: g.channel })))
        .filter((r) => r.installable && !heads.has(r.version))
    : [];
  return {
    pinned: Boolean(version && !head),
    channel: version ? (head ?? defaultChannelName) : defaultChannelName,
    version,
    older,
  };
}

/** Why an install can't go ahead, if it can't. */
export function installBlocked(project: CataloguePlugin | undefined, channel: string, chosen: { installable: boolean } | undefined): string | null {
  if (project?.lifecycleState === "retired") return "This plugin is retired by its publisher.";
  if (project && Object.keys(project.channels).length === 0) return "The registry lists no channels for this plugin.";
  if (chosen && !chosen.installable) return `The ${channel} channel points at a version that can't be installed.`;
  return null;
}

/**
 * The secrets a save sends: what was typed (or cleared) for a field the
 * operator changed, and exactly what came back for the rest, so a masked
 * value stays as it's stored.
 */
export function secretsBody(required: { key: string }[], stored: Record<string, string>, edits: Record<string, string>): Record<string, string> {
  return Object.fromEntries(required.map((s) => [s.key, s.key in edits ? edits[s.key]! : (stored[s.key] ?? "")]));
}

/** A stored secret comes back as this. */
export const MASK = "********";

export type VersionChange = { version: string; added: Capability[]; hosts: HostChange | null; accepted: Acceptance };

export const asksConsent = (change: Pick<VersionChange, "added" | "hosts">): boolean => change.added.length > 0 || change.hosts !== null;

/** The local name a namespace is bound to in a script: its last segment, made a safe identifier, as HappyView's own dashboard does. */
export function bindingFor(namespace: string): string {
  const last = namespace.split(".").pop() ?? namespace;
  const safe = last.replace(/[^A-Za-z0-9_$]/g, "_");
  return /^[0-9]/.test(safe) ? `_${safe}` : safe || "lib";
}

export const USAGE_LANGUAGES = [
  { value: "lua", label: "Lua", line: (b: string, ns: string) => `local ${b} = require("${ns}")` },
  { value: "javascript", label: "JavaScript", line: (b: string, ns: string) => `import ${b} from "${ns}";` },
  { value: "typescript", label: "TypeScript", line: (b: string, ns: string) => `import ${b} from "${ns}";` },
] as const;

export type UsageLanguage = (typeof USAGE_LANGUAGES)[number]["value"];

export const RISK_TONES: Record<string, "neutral" | "accent" | "warning" | "danger"> = { low: "neutral", medium: "accent", high: "warning", critical: "danger" };

export const TABS = ["overview", "versions", "permissions", "settings"] as const;
export type PluginTab = (typeof TABS)[number];
