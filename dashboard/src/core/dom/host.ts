import type { Child } from "./h";

/** Rules a host holds its instances to beyond their own. HappyView's own dashboard adds none. */
export type CorePolicy = {
  /** The instance publishes only https URLs, and its did:web setup finishes only once every check passes. */
  httpsOnly: boolean;
  /** Number settings held narrower than the instance allows, with help that says so. */
  settingBounds: Readonly<Record<string, { min: number; max: number; help: string }>>;
  /** The instance's limits come from a plan the host sells, and the words say so. */
  plans: boolean;
  /** A backfill of collections another source already backfills whole is refused, as it would fetch nothing. */
  refuseCoveredBackfills: boolean;
  /** The dashboard can't take space access grants on the instance, so it leaves out reading a space's or an account's records. */
  noAccessGrants: boolean;
};

export const NO_POLICY: CorePolicy = { httpsOnly: false, settingBounds: {}, plans: false, refuseCoveredBackfills: false, noAccessGrants: false };

/** What the dashboard hosting core's screens gives them: its navigation, its own links in plain words, and its policy. */
export type CoreHost = {
  /** `force` goes past unsaved changes: a redirect after the action that ended them. */
  navigate: (to: string, options?: { replace?: boolean; force?: boolean }) => void;
  /** Closes something opened over `to` (a detail sheet) the way Back would. */
  returnTo: (to: string) => void;
  linkify?: (text: string) => Child;
  policy?: CorePolicy;
};

let current: CoreHost | undefined;

export function setHost(host: CoreHost): void {
  current = host;
}

export function host(): CoreHost {
  if (!current) throw new Error("The dashboard hasn't set core's host.");
  return current;
}

/** The host's policy, or none before it's set. */
export const policy = (): CorePolicy => current?.policy ?? NO_POLICY;

/** `text` with the host's links in it, when it has any. */
export const linkified = (text: string): Child => current?.linkify?.(text) ?? text;
