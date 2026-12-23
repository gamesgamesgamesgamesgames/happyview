import type { Child } from "./h";

/** What the dashboard hosting core's screens gives them: its navigation and its own links in plain words. */
export type CoreHost = {
  /** `force` goes past unsaved changes: a redirect after the action that ended them. */
  navigate: (to: string, options?: { replace?: boolean; force?: boolean }) => void;
  /** Closes something opened over `to` (a detail sheet) the way Back would. */
  returnTo: (to: string) => void;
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
