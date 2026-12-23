import type { Child } from "./h";

/** Holds a navigation while a form has unsaved changes; returns true to hold it. */
export type NavigationBlocker = (to: string | null, proceed: () => void) => boolean;

/** What the dashboard hosting core's screens gives them: its navigation and its own links in plain words. */
export type CoreHost = {
  navigate: (to: string, options?: { replace?: boolean; force?: boolean }) => void;
  /** Closes something opened over `to` (a detail sheet) the way Back would. */
  returnTo: (to: string) => void;
  setBlocker: (blocker: NavigationBlocker | null) => void;
  blocker: () => NavigationBlocker | null;
  linkify?: (text: string) => Child;
};

let current: CoreHost | undefined;

export function setHost(host: CoreHost): void {
  current = host;
}

export function host(): CoreHost {
  if (!current) throw new Error("The dashboard hasn't set core's host.");
  return current;
}

/** `text` with the host's links in it, when it has any. */
export const linkified = (text: string): Child => current?.linkify?.(text) ?? text;
