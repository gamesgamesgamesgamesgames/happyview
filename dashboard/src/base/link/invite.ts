import { describeScope, groupScopes, type ScopeDescription, type ScopeGroup } from "./scopes";

/** What `/auth/linked-repo/info` says about an invite token. */
export type InviteInfo = {
  valid: boolean;
  appName: string;
  logoUrl: string | null;
  scopes: string[];
  reason: string | null;
  pinnedIdentifier: string | null;
  expiresAt: string | null;
};

const text = (value: unknown): string | null => (typeof value === "string" && value !== "" ? value : null);

export function toInviteInfo(wire: unknown): InviteInfo {
  const w = (wire ?? {}) as Record<string, unknown>;
  return {
    valid: w.valid === true,
    appName: text(w.app_name) ?? "An app",
    logoUrl: text(w.logo_url),
    scopes: Array.isArray(w.scopes) ? w.scopes.filter((s): s is string => typeof s === "string") : [],
    reason: text(w.reason),
    pinnedIdentifier: text(w.pinned_identifier),
    expiresAt: text(w.expires_at),
  };
}

/** The permissions worth weighing, grouped, and whether the plumbing every grant carries is asked for too. */
export function permissions(scopes: string[]): { groups: ScopeGroup[]; capabilities: ScopeDescription[]; basic: boolean } {
  const described = scopes.map(describeScope);
  const capabilities = described.filter((d) => !d.quiet);
  return { groups: groupScopes(capabilities), capabilities, basic: described.some((d) => d.quiet) };
}

export async function readInvite(instanceUrl: string, token: string, signal?: AbortSignal): Promise<InviteInfo> {
  const url = new URL("/auth/linked-repo/info", instanceUrl);
  url.searchParams.set("token", token);
  const response = await fetch(url, { signal, credentials: "omit" });
  if (!response.ok) throw new Error(`The instance answered ${response.status}.`);
  return toInviteInfo(await response.json());
}

/** Where Continue goes: the instance starts the OAuth flow at the account's own PDS. */
export function startUrl(instanceUrl: string, token: string, handle: string): string {
  const url = new URL("/auth/linked-repo/start", instanceUrl);
  url.searchParams.set("token", token);
  if (handle) url.searchParams.set("handle", handle);
  return url.toString();
}

export type LinkResult = "success" | "expired" | "mismatch" | "already_linked" | "failed" | "gone";

export const RESULTS: Record<LinkResult, { title: string; text: (handle: string | null) => string; note?: string }> = {
  success: {
    title: "Repo linked",
    text: (handle) =>
      `${handle ? `${handle} is now linked.` : "Your repo is now linked."} You can review or revoke this access at any time from your own account or PDS settings.`,
  },
  expired: {
    title: "This link expired",
    text: () => "The authorization took too long to complete, or it was already finished elsewhere. Ask whoever sent you the link for a fresh one.",
  },
  mismatch: {
    title: "Wrong account authorized",
    text: () =>
      "You approved this from a different account than the one this link was issued for. Make sure you're signed into the correct account, then open the link again to retry.",
    note: "No action was taken on the account you meant to link, so it's safe to try again.",
  },
  already_linked: {
    title: "Already linked",
    text: () => "This repo is already linked. There's nothing more you need to do.",
  },
  failed: {
    title: "Something went wrong",
    text: () => "We couldn't complete the connection. Try opening the link again, and if it keeps failing, contact whoever sent it to you.",
  },
  gone: {
    title: "Request withdrawn",
    text: () => "Whoever sent this link canceled the request before you finished. You don't need to do anything. Reach out to them if you still need to grant access.",
  },
};

export function linkResult(search: string): { status: LinkResult; handle: string | null } {
  const params = new URLSearchParams(search);
  const status = params.get("status");
  return { status: status !== null && Object.hasOwn(RESULTS, status) ? (status as LinkResult) : "failed", handle: text(params.get("handle")) };
}
