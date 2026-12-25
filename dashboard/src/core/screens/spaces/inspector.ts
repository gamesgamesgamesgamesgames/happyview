import { AdminApiError } from "../../data/api";
import type { AccessGrant, RetiredSpace, SpaceAppAccess, SpaceConversion, SpaceRule } from "../../data/types";
import type { CorePolicy } from "../../dom/host";

/** The inspector is off, which closes every space's page, not just its records. */
export const inspectorClosed = (cause: unknown) => cause instanceof AdminApiError && cause.code === "SpaceInspectorDisabled";

const PREVIEWABLE = new Set(["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif"]);

/** The raster image type a blob previews as, or null: anything else is only saved. */
export function previewType(type: string): string | null {
  const bare = type.split(";")[0]!.trim().toLowerCase();
  return PREVIEWABLE.has(bare) ? bare : null;
}

/** A blob's saved copy, typed so the browser downloads it rather than opening it. */
export const asDownload = (blob: Blob): Blob => new Blob([blob], { type: "application/octet-stream" });

const DURATIONS = [5, 15, 30, 60, 120, 240, 480];
const DAY = 24 * 60;

/** The lengths a moderator can pick, in minutes: the usual ones up to the instance's maximum, and the maximum. */
export function grantDurations(maxMinutes: number): number[] {
  return [...new Set([...DURATIONS.filter((d) => d <= maxMinutes), maxMinutes])].sort((a, b) => a - b);
}

const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? "" : "s"}`;

export function durationLabel(minutes: number): string {
  if (minutes < 60) return plural(minutes, "minute");
  if (minutes >= DAY && minutes % DAY === 0) return plural(minutes / DAY, "day");
  return plural(Math.round((minutes / 60) * 10) / 10, "hour");
}

/** "12:05 left", or "2:12:05 left" past an hour. */
export function timeLeft(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = String(total % 60).padStart(2, "0");
  return hours > 0 ? `${hours}:${String(minutes).padStart(2, "0")}:${seconds} left` : `${minutes}:${seconds} left`;
}

/** The CIDs of the blob refs anywhere in a record, each once. */
export function blobCids(value: unknown, found = new Set<string>()): string[] {
  if (Array.isArray(value)) for (const item of value) blobCids(item, found);
  else if (value && typeof value === "object") {
    const obj = value as Record<string, unknown>;
    const ref = obj.ref as Record<string, unknown> | undefined;
    if (obj.$type === "blob" && typeof ref?.$link === "string") found.add(ref.$link);
    for (const child of Object.values(obj)) blobCids(child, found);
  }
  return [...found];
}

export function ruleLabel(rule: SpaceRule): string {
  switch (rule.kind) {
    case "public":
      return "Anyone";
    case "members":
      return "Members";
    case "app":
      return "Its managing app";
    case "other":
      return rule.type || "Not set";
  }
}

export function appAccessLabel(access: SpaceAppAccess): string {
  switch (access.kind) {
    case "open":
      return "Any app";
    case "allow-list":
      return access.allowed.length === 1 ? "1 app on its allow list" : `${access.allowed.length} apps on its allow list`;
    case "other":
      return access.type || "Not set";
  }
}

/** The managing apps a space's rules name, each once. */
export function namedApps(rules: SpaceRule[]): string[] {
  return [...new Set(rules.flatMap((rule) => (rule.kind === "app" ? [rule.app] : [])))];
}

/** The author a grant fixes: an account grant reads only that account's records. */
export const fixedAuthor = (grant: Pick<AccessGrant, "scope" | "target"> | null): string | null => (grant?.scope === "account" ? grant.target : null);

/** Members to filter by, and the account an account grant covers when it wrote here without being a member. */
export function authorChoices(members: string[], grant: Pick<AccessGrant, "scope" | "target"> | null): string[] {
  const account = fixedAuthor(grant);
  return account && !members.includes(account) ? [...members, account] : members;
}

export const CONVERSIONS: Record<SpaceConversion, { label: string; title: string; body: string; done: string }> = {
  memberspace: {
    label: "Convert to memberspace",
    title: "Convert to a memberspace?",
    body: "The member list will govern reads and writes, and the managing app won't any more. Members and invites stay.",
    done: "Converted to a memberspace.",
  },
  managedspace: {
    label: "Convert to managedspace",
    title: "Convert to a managedspace?",
    body: "The managing app will govern reads and writes. Every member and outstanding invite is removed, and converting back won't restore them.",
    done: "Converted to a managedspace.",
  },
};

/** A retired space's rule, as its notice says it. */
export const ruleWords = (rule: SpaceRule) => (rule.kind === "public" ? "anyone" : rule.kind === "members" ? "members" : rule.kind === "app" ? `managing app ${rule.app}` : rule.type || "not set");

/** What converting to a managedspace drops besides the members. */
export function conversionBody(space: Pick<RetiredSpace, "allowedApps">, to: SpaceConversion): string {
  const allowed = space.allowedApps?.length ?? 0;
  const dropped = to === "managedspace" && allowed > 0 ? ` Its app allow list (${allowed} ${allowed === 1 ? "app" : "apps"}) is dropped too, because a managedspace has none.` : "";
  return `${CONVERSIONS[to].body}${dropped}`;
}

/** Whether the viewer reads records under access grants here: they hold the permission, and the host lets the dashboard take grants. */
export const readsUnderGrants = (holds: (permission: string) => boolean, policy: CorePolicy): boolean => !policy.noAccessGrants && holds("spaces:inspect");
