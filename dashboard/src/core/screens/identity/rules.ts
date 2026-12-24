import type { AdminApi, IdentityMode, IdentitySetupStatus } from "../../data/api";
import type { ServiceIdentity } from "../../data/types";
import { hostOfUrl, reachFromServed, webHostOf, type Reach } from "./didWebChecks";
import { FRAGMENT_ID, METHOD_NAME, RESERVED_METHODS } from "./serviceEntry";

export const IDENTITY_MODES: Record<string, string> = {
  did_web: "A did:web from the instance's address",
  did_plc: "A did:plc the instance manages",
  attach_account: "An existing atproto account's DID",
  not_exposed: "No identity on the network",
};

/** The modes, as HappyView's setup offers them (setup-identity-mode.tsx). */
export const MODES: {
  value: IdentityMode;
  label: string;
  description: string;
  recommended?: boolean;
}[] = [
  {
    value: "did_web",
    label: "Use your domain",
    description: "A did:web from the instance's own address. No keys to keep.",
    recommended: true,
  },
  {
    value: "attach_account",
    label: "Use an existing AT Protocol account",
    description: "The account's DID lists this instance. You sign in as the account, and confirm with a code it's emailed.",
  },
  {
    value: "did_plc",
    label: "Create a new network identity",
    description: "A new did:plc the instance manages. You keep its rotation key.",
  },
  {
    value: "not_exposed",
    label: "Skip for now",
    description: "No identity on the network: standard AT Protocol app routing won't be available.",
  },
];

/** Leaving these loses something that can't be got back from here, so the change is typed. */
const TYPED: IdentityMode[] = ["did_plc", "attach_account"];

/**
 * Whether leaving `current` asks for the DID typed: a did:plc or an attached
 * account always; a did:web only when its domain was chosen (hv#623).
 */
export function needsTypedDid(current: IdentityMode, did: string | null | undefined, chooses: boolean, chosen: string | null): boolean {
  if (!did) return false;
  return TYPED.includes(current) || (current === "did_web" && chooses && chosen !== null);
}

/** The did:web domain to send: only where the instance takes one; before, a did:web uses the primary domain. */
export function hostToSend(mode: IdentityMode | null, chooses: boolean, picked: string | null): string | undefined {
  return mode === "did_web" && chooses ? (picked ?? undefined) : undefined;
}

export type HostCheck = { state: "checking" } | { state: "ok" } | { state: "failed"; reason: string };
type Host = NonNullable<IdentitySetupStatus["didWeb"]>["hosts"][number];

/** The first domain that passed: the current one, else the primary, else any. */
export function firstUsable(hosts: Host[], checks: Record<string, HostCheck>, current: string | null): string | null {
  const ok = (h: string) => checks[h]?.state === "ok";
  if (current && ok(current)) return current;
  return hosts.find((h) => h.primary && ok(h.host))?.host ?? hosts.find((h) => ok(h.host))?.host ?? null;
}

type Access = "all" | "specific";

/** What saving changes: the mode, and the lexicons bound and unbound (only while specific). */
export function accessChanges(saved: { access: Access; bound: string[] }, draft: { access: Access; bound: Set<string> }) {
  const before = new Set(saved.bound);
  return {
    access: draft.access !== saved.access ? draft.access : null,
    add: draft.access === "specific" ? [...draft.bound].filter((n) => !before.has(n)).sort() : [],
    remove: draft.access === "specific" ? [...before].filter((n) => !draft.bound.has(n)).sort() : [],
  };
}

/** A fragment id's problem, if any, as it's typed. */
export const fragmentProblem = (fragment: string): string | undefined =>
  fragment.trim() && !FRAGMENT_ID.test(fragment.trim()) ? "Start with a letter; then letters, numbers, - and _." : undefined;

/** A verification method's name, without its #. */
export const keyName = (typed: string) => typed.trim().replace(/^#/, "");

/** A new key's name's problem, if any: badly formed, the instance's own, or already in the document. */
export function keyNameProblem(name: string, taken: string[]): string | undefined {
  if (!name) return undefined;
  if (!METHOD_NAME.test(name)) return "Letters, numbers and _ only.";
  if (RESERVED_METHODS.includes(name)) return `#${name} is managed by the instance.`;
  if (taken.includes(name)) return `#${name} is already in the document.`;
  return undefined;
}

/** Where this browser keeps when it last published the services, per instance. */
const syncedKey = (basePath: string) => `hv-plc-synced:${basePath}`;
const changedKey = (basePath: string) => `hv-plc-changed:${basePath}`;

function stamp(key: string) {
  try {
    localStorage.setItem(key, String(Date.now()));
  } catch {
    // Storage refused: the reminder just doesn't show.
  }
}
function stamped(key: string): number {
  try {
    return Number(localStorage.getItem(key) ?? 0);
  } catch {
    return 0;
  }
}

/**
 * Whether Sync to PLC is offered: to settings:manage, on a finished did:plc
 * or attached account, and only where the identity steps are on
 * (identityModes), until Sync has run against a real instance (MARVIN, Dec 3).
 */
export function canSyncPlc(identityModes: boolean, canManage: boolean, identity: ServiceIdentity | null | undefined): boolean {
  return identityModes && canManage && Boolean(identity?.setupComplete && identity.did && (identity.mode === "did_plc" || identity.mode === "attach_account"));
}

/** A service entry was added or removed here since the last sync from this browser. */
export const markServicesChanged = (basePath: string) => stamp(changedKey(basePath));
export const markServicesSynced = (basePath: string) => stamp(syncedKey(basePath));
export const servicesNeedSync = (basePath: string): boolean => stamped(changedKey(basePath)) > stamped(syncedKey(basePath));

/** What did:web setup checks, as read from the instance. */
export type WebSetupRead = {
  host: string | null;
  doc: { ok: true; value: unknown } | { ok: false; error: unknown };
  reach: Reach;
};

/**
 * Reads what did:web setup checks. Where the instance's setup status carries
 * `did_web` (hv#623; detected, not by version: MARVIN, Dec 3), the domain is
 * the chosen one and reach is the instance's own check of it. Otherwise the
 * domain is the primary (else the DID's own), and reach is what the
 * dashboard's address serves at /.well-known/did.json.
 */
export async function readWebSetup(api: AdminApi, did: string | null): Promise<WebSetupRead> {
  const settle = <T>(p: Promise<T>) =>
    p.then(
      (value) => ({ ok: true as const, value }),
      (error: unknown) => ({ ok: false as const, error }),
    );
  const message = (error: unknown) => (error instanceof Error ? error.message : "no answer");
  const [domains, status, doc] = await Promise.all([settle(api.listDomains()), settle(api.identitySetup.status()), settle(api.identitySetup.didDocument())]);
  const choice = status.ok ? status.value.didWeb : undefined;
  const primary = domains.ok ? domains.value.find((d) => d.primary) : undefined;
  const host = choice?.chosen ?? (primary ? hostOfUrl(primary.url) : null) ?? webHostOf(did);
  let reach: Reach = { ok: false, problem: "Not checked." };
  if (host) {
    if (choice) {
      // The instance asks the domain itself (hv#623), so a domain this dashboard doesn't use can't falsely fail.
      const checked = await settle(api.identitySetup.checkDidWebHost(host));
      reach = !checked.ok
        ? {
            ok: false,
            problem: `Couldn't check ${host}: ${message(checked.error)}`,
          }
        : checked.value.ok
          ? { ok: true }
          : { ok: false, problem: checked.value.reason };
    } else {
      const served = await settle(api.identitySetup.publishedDidDocument());
      reach = reachFromServed(host, served.ok ? served : { ok: false, error: message(served.error) });
    }
  }
  return { host, doc, reach };
}

/** The attach sign-in under way in this tab: whose, and since when (HappyView keeps the same, for 10 minutes). */
const ATTACH_KEY = "hv-attach-sign-in";
const ATTACH_MS = 10 * 60_000;
type AttachPending = { did: string; at: number; state: string };

export function readPending(): AttachPending | null {
  try {
    const raw = sessionStorage.getItem(ATTACH_KEY);
    return raw ? (JSON.parse(raw) as AttachPending) : null;
  } catch {
    return null;
  }
}

export function writePending(value: AttachPending | null): void {
  try {
    if (value) sessionStorage.setItem(ATTACH_KEY, JSON.stringify(value));
    else sessionStorage.removeItem(ATTACH_KEY);
  } catch {
    // Storage refused: the return says the sign-in expired, and it's asked again.
  }
}

/** A return from the attach sign-in: the error it brought (its words only for this tab's own sign-in), or the state that sign-in was handed, once and in time. */
export function attachReturn(
  query: URLSearchParams,
  account: string,
  pending: AttachPending | null,
  now = Date.now(),
): { failure: string } | { state: string } | null {
  const returned = query.get("attach_state");
  if (!returned) return null;
  const ours = pending !== null && pending.did === account && pending.state === returned && now - pending.at <= ATTACH_MS;
  if (query.get("attach") === "error") {
    const message = ours ? query.get("message") : null;
    return {
      failure: `The sign-in didn't finish${message ? `: ${message.slice(0, 200)}` : ""}. Sign in again.`,
    };
  }
  if (!ours) return { failure: "That sign-in has expired. Sign in again." };
  return { state: returned };
}

/** The address without the sign-in's return. */
export function withoutAttach(path: string, query: URLSearchParams): string {
  const rest = new URLSearchParams(query);
  for (const key of ["attach_state", "attach", "message"]) rest.delete(key);
  return `${path}${rest.toString() ? `?${rest}` : ""}`;
}
