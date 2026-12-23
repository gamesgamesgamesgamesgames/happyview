import type { HappyViewBrowserClient } from "@happyview/oauth-client-browser";

export type Resolution =
  | { status: "idle" }
  | { status: "resolving" }
  | { status: "resolved"; did: string; pds: string }
  | { status: "not-found" }
  | { status: "unreachable" };

const PDS_SERVICE = "AtprotoPersonalDataServer";

/**
 * A DID document's service `type` is `string | string[]` per the spec, so an
 * equality check silently misses documents that use the array form.
 */
function isPdsService(type: string | string[]): boolean {
  return Array.isArray(type) ? type.includes(PDS_SERVICE) : type === PDS_SERVICE;
}

/**
 * Resolve a handle to its DID and PDS before sending anyone anywhere.
 *
 * This is what separates a good OAuth entry screen from a bad one. Most bounce
 * the user out to a remote server and let IT deliver the bad news about a
 * typo. The SDK exposes its resolvers, so a mistyped handle is caught here,
 * in place, with the field still focused and the value intact.
 *
 * Advisory only: submission is never blocked on the result.
 */
export async function resolveHandle(client: HappyViewBrowserClient, handle: string): Promise<Resolution> {
  try {
    const did = await client.handleResolver.resolve(handle);
    if (!did) return { status: "not-found" };

    const document = await client.didResolver.resolve(did);
    const service = document.service?.find((s) => isPdsService(s.type));

    // serviceEndpoint may be a string, a map, or an array. Only the string
    // form is a usable PDS URL; anything else is a document we don't
    // understand, which is not the same as a handle that doesn't exist.
    const endpoint =
      typeof service?.serviceEndpoint === "string"
        ? service.serviceEndpoint
        : undefined;
    if (!endpoint) return { status: "unreachable" };

    return { status: "resolved", did, pds: new URL(endpoint).host };
  } catch {
    // Resolvers throw for a malformed handle and for a network failure alike.
    // Report unreachable rather than claiming the handle is wrong.
    return { status: "unreachable" };
  }
}
