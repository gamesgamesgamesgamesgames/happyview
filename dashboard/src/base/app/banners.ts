import type { InstalledPlugin } from "../../core/data/plugins";
import type { DatabaseStatus, DbInfo, IngestStatus, TelemetrySettings, UpdateStatus } from "../../core/data/types";
import { newTab } from "../../core/dom/bits";
import { button, h, type Child } from "../../core/dom/h";
import { formatBytes } from "../../core/format";
import type { NavBadge } from "../../core/shell/nav";

/** A security release's notice comes back a day after it's dismissed; a routine one stays dismissed until the next version. */
const SECURITY_SNOOZE_MS = 24 * 60 * 60 * 1000;

export type Dismissal = { version: string; at: number };

export function dismissed(offer: { version: string; severity: "routine" | "security" }, dismissal: Dismissal | null, now = Date.now()): boolean {
  if (!dismissal || dismissal.version !== offer.version) return false;
  return offer.severity !== "security" || now - dismissal.at < SECURITY_SNOOZE_MS;
}

const banner = (tone: "accent" | "warning" | "danger", label: string, text: Child, actions?: Child) =>
  h(
    "section",
    { class: "hv-notice hv-banner", "data-tone": tone === "accent" ? undefined : tone, "aria-label": label },
    h("p", null, text),
    actions ? h("div", { class: "hv-section-actions" }, actions) : null,
  );

/** That a newer HappyView is out, with its release notes and, for an instance its owner upgrades, how to. */
export function updateBanner(status: UpdateStatus, dismiss: () => void): HTMLElement | null {
  const offer = status.available;
  if (!offer) return null;
  const security = offer.severity === "security";
  return banner(
    security ? "danger" : "accent",
    "HappyView update",
    [
      security ? `HappyView ${offer.version} is a security release. You're on ${status.current}.` : `HappyView ${offer.version} is available. You're on ${status.current}.`,
      status.managed ? " Your hosting provider handles upgrades for this instance." : "",
    ],
    [
      offer.releaseUrl && newTab(offer.releaseUrl, "Release notes"),
      !status.managed && offer.upgradeGuideUrl && newTab(offer.upgradeGuideUrl, "How to upgrade"),
      button({ variant: "ghost", size: "sm", onclick: dismiss }, "Dismiss"),
    ],
  );
}

export function ingestBanner(status: IngestStatus): HTMLElement | null {
  if (!status.paused) return null;
  return banner(
    "warning",
    "Ingest paused",
    status.invalid
      ? "Ingest is paused: INGEST_PAUSED is set to something other than true or false, so ingest stays paused until it's fixed and the server restarts."
      : "Ingest is paused. No new records are ingested and no backfill runs until it resumes. Everything already stored is still served.",
  );
}

/** Asked once per instance, of whoever can answer: telemetry settings show `prompted` until someone does. */
export function telemetryBanner(settings: TelemetrySettings, answer: (review: boolean) => void): HTMLElement | null {
  if (settings.prompted || settings.managed) return null;
  return banner(
    "accent",
    "Telemetry",
    "Help shape HappyView. Anonymous usage reports tell us which features to keep building. No records, handles, or DIDs are ever included.",
    [button({ size: "sm", onclick: () => answer(true) }, "Review"), button({ variant: "ghost", size: "sm", onclick: () => answer(false) }, "Not now")],
  );
}

const AND = new Intl.ListFormat("en", { type: "conjunction" });

const review = (href: string, onclick?: () => void) =>
  h("a", { class: "hv-button hv-button--secondary hv-button--sm", href, onclick }, h("span", { class: "hv-button-body" }, h("span", null, "Review")));
const dismissButton = (dismiss: () => void) => button({ variant: "ghost", size: "sm", onclick: dismiss }, "Dismiss");

/** Why the instance needs a restart: a vacuum waiting on the next start, or a backfill pool too small for its settings. */
export function restartReasons(database: Pick<DatabaseStatus, "vacuum"> | null, pools: Pick<DbInfo, "restartRecommended"> | null): string[] {
  return [
    database?.vacuum?.requestedAt && "A vacuum is scheduled for the next start.",
    pools?.restartRecommended && "The backfill pool is too small for the concurrency settings.",
  ].filter((r): r is string => Boolean(r));
}

export function restartBanner(reasons: string[], href: string): HTMLElement | null {
  if (reasons.length === 0) return null;
  return banner("warning", "Restart required", ["The instance needs a restart. ", reasons.join(" ")], review(href));
}

/** Startup configuration problems the server reports in /config. */
export function configBanner(errors: string[]): HTMLElement | null {
  if (errors.length === 0) return null;
  return banner("danger", "Server misconfiguration", [
    h("strong", null, "Server misconfiguration. "),
    errors.join(" "),
    " What it affects stays off until it's fixed and the server restarts.",
  ]);
}

export type VacuumSeen = { result: string | null; prompt: boolean };

/**
 * How the last vacuum went, since it runs at a start nobody watches, or,
 * for a SQLite database never vacuumed, that one can reclaim space. Each
 * stays until it's reviewed or dismissed.
 */
export function vacuumBanner(status: Pick<DatabaseStatus, "backend" | "vacuum">, seen: VacuumSeen, href: string, mark: (seen: Partial<VacuumSeen>) => void): HTMLElement | null {
  const vacuum = status.vacuum;
  if (status.backend !== "sqlite" || !vacuum) return null;
  const result = vacuum.lastResult;
  if (result && seen.result !== result.at) {
    const done = () => mark({ result: result.at });
    return banner(
      result.error ? "danger" : "accent",
      "Vacuum",
      result.error ? `The vacuum failed: ${result.error}` : `The vacuum reclaimed ${formatBytes(result.reclaimed)}.`,
      [review(href, done), dismissButton(done)],
    );
  }
  if (vacuum.completedAt || vacuum.requestedAt || seen.prompt) return null;
  const done = () => mark({ prompt: true });
  return banner("accent", "Vacuum", "If disk use keeps growing as you delete records, a one-time vacuum reclaims the space.", [review(href, done), dismissButton(done)]);
}

export type PluginUpdate = Pick<InstalledPlugin, "id" | "name"> & { version: string };

/** The plugin updates not yet dismissed at their version. */
export function pluginUpdates(plugins: InstalledPlugin[], seen: (id: string) => string | null): PluginUpdate[] {
  return plugins.flatMap((p) => (p.updateAvailable && p.latestVersion && seen(p.id) !== p.latestVersion ? [{ id: p.id, name: p.name, version: p.latestVersion }] : []));
}

export function pluginBanner(updates: PluginUpdate[], href: (id?: string) => string, dismiss: () => void): HTMLElement | null {
  if (updates.length === 0) return null;
  const names = updates.map((u) => `${u.name} ${u.version}`);
  return banner(
    "accent",
    "Plugin updates",
    updates.length === 1 ? `${names[0]} is available.` : `Updates are available: ${AND.format(names)}.`,
    [review(href(updates.length === 1 ? updates[0]!.id : undefined), dismiss), dismissButton(dismiss)],
  );
}

export function pluginBadge(plugins: InstalledPlugin[]): NavBadge | undefined {
  const n = plugins.filter((p) => p.updateAvailable).length;
  return n > 0 ? { text: String(n), label: n === 1 ? "1 plugin update" : `${n} plugin updates`, tone: "accent" } : undefined;
}

export function deadLetterBadge(count: number): NavBadge | undefined {
  return count > 0 ? { text: count > 99 ? "99+" : String(count), label: count === 1 ? "1 unresolved dead letter" : `${count} unresolved dead letters`, tone: "danger" } : undefined;
}
