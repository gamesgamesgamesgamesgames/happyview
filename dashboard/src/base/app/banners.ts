import type { IngestStatus, TelemetrySettings, UpdateStatus } from "../../core/data/types";
import { newTab } from "../../core/dom/bits";
import { button, h, type Child } from "../../core/dom/h";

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
