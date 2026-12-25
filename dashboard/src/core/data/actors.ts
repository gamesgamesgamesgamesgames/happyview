import type { AdminApi } from "./api";

/**
 * What a DID shows as: its handle, checked both ways by the instance. No
 * avatar: the browser doesn't fetch from an account's PDS, a did:web host or
 * a public AppView (review, Dec 2), and the instance doesn't serve avatars yet.
 */
export type Actor = { handle?: string };

const cache = new WeakMap<AdminApi, Map<string, Promise<Actor>>>();

/** A DID worth asking about: did:plc's 24 base32 characters, or a did:web host. */
export const WELL_FORMED = /^did:(plc:[a-z2-7]{24}|web:[a-z0-9.-]+(%3A\d+)?)$/;

export function actorFor(api: AdminApi, did: string): Promise<Actor> {
  let known = cache.get(api);
  if (!known) cache.set(api, (known = new Map()));
  let found = known.get(did);
  if (!found) {
    found = api.resolveIdentity(did).then(
      (r) => ({ handle: r.did === did && r.handle ? r.handle : undefined }),
      () => {
        // Not kept: a passing failure is asked again next time (review, Dec 2).
        known.delete(did);
        return {};
      },
    );
    known.set(did, found);
  }
  return found;
}

const profiles = new WeakMap<AdminApi, Map<string, Promise<{ handle?: string; displayName?: string }>>>();

/** A DID's handle and display name, as the instance reads them from its profile record. */
export function profileFor(api: AdminApi, did: string): Promise<{ handle?: string; displayName?: string }> {
  let known = profiles.get(api);
  if (!known) profiles.set(api, (known = new Map()));
  let found = known.get(did);
  if (!found) {
    found = api.resolveIdentity(did, { profile: true }).then(
      (r) => (r.did === did ? { handle: r.handle ?? undefined, displayName: r.displayName } : {}),
      () => {
        known.delete(did);
        return {};
      },
    );
    known.set(did, found);
  }
  return found;
}

/**
 * The DID an account typed as a handle or DID stands for, checked by the
 * instance: a handle counts only when its DID names it back.
 */
export async function confirmAccount(api: Pick<AdminApi, "resolveIdentity">, typed: string): Promise<string> {
  const value = typed.trim().replace(/^@/, "");
  const found = await api.resolveIdentity(value);
  // A DID must come back as itself (review, Dec 3).
  if (value.startsWith("did:")) {
    if (found.did !== value) throw new Error(`${value} didn't resolve to itself, so it can't be confirmed.`);
    return found.did;
  }
  if (!found.handle || found.handle.toLowerCase() !== value.toLowerCase()) throw new Error(`${value} doesn't match its DID's handle, so it can't be confirmed.`);
  return found.did;
}

/** No avatar: the browser loads nothing from Bluesky's CDN or an account's PDS (review, Dec 2). */
export type ActorHit = { did: string; handle: string; displayName?: string };

/** waow.tech's public actor typeahead (Trezy, Dec 2): handles as they're typed. */
const TYPEAHEAD = "https://typeahead.waow.tech/xrpc/app.bsky.actor.searchActorsTypeahead";

export async function searchActors(q: string, signal?: AbortSignal): Promise<ActorHit[]> {
  const res = await fetch(`${TYPEAHEAD}?q=${encodeURIComponent(q)}&limit=6`, { signal });
  if (!res.ok) return [];
  const body = (await res.json()) as { actors?: { did?: unknown; handle?: unknown; displayName?: unknown }[] };
  return (body.actors ?? [])
    .filter((a): a is { did: string; handle: string; displayName?: unknown } => typeof a.did === "string" && typeof a.handle === "string")
    .map((a) => ({
      did: a.did,
      handle: a.handle,
      displayName: typeof a.displayName === "string" && a.displayName.trim() ? a.displayName : undefined,
    }));
}
