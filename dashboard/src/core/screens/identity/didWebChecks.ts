/**
 * The did:web setup's checks (MARVIN, Dec 3, in place of "Check it, then
 * finish."): the document names the instance's domain, lists the instance
 * as a service, has a key, and its domain serves it where resolvers look.
 * Pure, so the rules are tested apart from the screen.
 */

/** `advisory`: a failure is said, but doesn't hold Finish (spaces-fix, Dec 3: no service yet is normal right after setup). */
export type DidWebCheck = { key: "id" | "service" | "key" | "reachable"; label: string; ok: boolean; problem?: string; advisory?: boolean };

/** Whether setup can finish: every check that isn't advisory passed. */
export const checksPass = (checks: DidWebCheck[]) => checks.every((c) => c.ok || c.advisory);

/**
 * How did:web setup can finish once the document is read: when every check
 * passes, or anyway (a LAN or plain-http install) where the host doesn't
 * hold the instance to https.
 */
export function finishable(checks: DidWebCheck[] | null, httpsOnly: boolean): "finish" | "anyway" | null {
  if (checks !== null && checksPass(checks)) return "finish";
  return httpsOnly ? null : "anyway";
}

/** The host a did:web names (a port is written %3A), or null. */
export function webHostOf(did: string | null | undefined): string | null {
  if (!did?.startsWith("did:web:")) return null;
  const rest = did.slice("did:web:".length);
  // did:web paths (did:web:host:path) aren't HappyView's; the host is all it uses.
  if (!rest || rest.includes(":")) return null;
  return decodeURIComponent(rest).toLowerCase();
}

/** The did:web for a host: a port's colon is written %3A. */
export function didWebFor(host: string): string {
  return `did:web:${host.toLowerCase().replace(/:/g, "%3A")}`;
}

/** The host of a domain's URL, with its port when it has one. */
export function hostOfUrl(url: string): string | null {
  try {
    return new URL(url).host.toLowerCase();
  } catch {
    return null;
  }
}

type Doc = { id?: unknown; service?: unknown; verificationMethod?: unknown };
const asDoc = (value: unknown): Doc => (value && typeof value === "object" ? (value as Doc) : {});
const trimSlash = (url: string) => url.replace(/\/+$/, "").toLowerCase();

/** Whether a document lists `https://<host>` as a service endpoint. */
function listsEndpoint(doc: Doc, host: string): boolean {
  if (!Array.isArray(doc.service)) return false;
  const want = trimSlash(`https://${host}`);
  return doc.service.some((s) => {
    const endpoint = (s as { serviceEndpoint?: unknown } | null)?.serviceEndpoint;
    return typeof endpoint === "string" && trimSlash(endpoint) === want;
  });
}

function hasKey(doc: Doc): boolean {
  return (
    Array.isArray(doc.verificationMethod) &&
    doc.verificationMethod.some((m) => {
      const key = (m as { publicKeyMultibase?: unknown } | null)?.publicKeyMultibase;
      return typeof key === "string" && key.length > 0;
    })
  );
}

/** Whether resolvers can fetch the document from the domain, and if not, why. */
export type Reach = { ok: true } | { ok: false; problem: string };

/**
 * Reach, from what the instance's address answers at /.well-known/did.json:
 * before hv#623, the only way to look, and only right for the address the
 * dashboard reaches the instance on.
 */
export function reachFromServed(host: string, served: { ok: true; value: unknown } | { ok: false; error: string }): Reach {
  const url = `https://${host}/.well-known/did.json`;
  if (!served.ok) return { ok: false, problem: `${url} didn't answer with it: ${served.error}` };
  const servedId = asDoc(served.value).id;
  if (servedId === didWebFor(host)) return { ok: true };
  return { ok: false, problem: typeof servedId === "string" ? `${url} answers with ${servedId} instead.` : `${url} doesn't answer with a DID document.` };
}

/** The four checks: three on the document the instance builds, and whether its domain serves it. */
export function didWebChecks(host: string, doc: unknown, reach: Reach): DidWebCheck[] {
  const expected = didWebFor(host);
  const d = asDoc(doc);
  const id = typeof d.id === "string" ? d.id : null;
  return [
    {
      key: "id",
      label: "ID matches the domain",
      ok: id === expected,
      problem: id ? `Its ID is ${id}, not ${expected}.` : "It has no ID.",
    },
    {
      key: "service",
      label: "Lists a service for apps",
      ok: listsEndpoint(d, host),
      advisory: true,
      problem: "Apps can't reach the instance until it does.",
    },
    {
      key: "key",
      label: "Has a verification key",
      ok: hasKey(d),
      problem: "Without one, nothing the instance signs can be checked.",
    },
    {
      key: "reachable",
      label: "Served on the domain",
      ok: reach.ok,
      problem: reach.ok ? undefined : reach.problem,
    },
  ];
}
