import { expect, test } from "bun:test";
import { didWebChecks as checksOf, didWebFor, finishable, hostOfUrl, reachFromServed, webHostOf, type DidWebCheck } from "./didWebChecks";

const didWebChecks = (h: string, doc: unknown, served: Parameters<typeof reachFromServed>[1]) => checksOf(h, doc, reachFromServed(h, served));

const host = "birbhouse1.happyproto.at";
const good = {
  id: "did:web:birbhouse1.happyproto.at",
  verificationMethod: [{ id: "#atproto", type: "Multikey", publicKeyMultibase: "zDnae123" }],
  service: [{ id: "#bsky_appview", type: "BskyAppView", serviceEndpoint: "https://birbhouse1.happyproto.at" }],
};
const okOf = (checks: ReturnType<typeof didWebChecks>) => Object.fromEntries(checks.map((c) => [c.key, c.ok]));

test("a document resolvers can use passes every check", () => {
  expect(okOf(didWebChecks(host, good, { ok: true, value: good }))).toEqual({ id: true, service: true, key: true, reachable: true });
});

test("each failure says what's wrong", () => {
  const checks = didWebChecks(host, { ...good, id: "did:web:other.example", service: [], verificationMethod: [] }, { ok: false, error: "The instance answered 404." });
  expect(checks.every((c) => !c.ok)).toBe(true);
  expect(checks[0]!.problem).toContain("did:web:other.example");
  expect(checks[3]!.problem).toContain("https://birbhouse1.happyproto.at/.well-known/did.json");
  expect(checks[3]!.problem).toContain("404");
});

test("the served document must be this domain's", () => {
  const checks = didWebChecks(host, good, { ok: true, value: { ...good, id: "did:web:internal.local" } });
  expect(okOf(checks).reachable).toBe(false);
  expect(checks[3]!.problem).toContain("did:web:internal.local");
});

test("an endpoint with a trailing slash or other case still counts", () => {
  const doc = { ...good, service: [{ serviceEndpoint: "https://BIRBHOUSE1.happyproto.at/" }] };
  expect(okOf(didWebChecks(host, doc, { ok: true, value: good })).service).toBe(true);
});

test("a key without its public key doesn't count", () => {
  expect(okOf(didWebChecks(host, { ...good, verificationMethod: [{ id: "#atproto" }] }, { ok: true, value: good })).key).toBe(false);
});

test("hosts and did:webs, with ports", () => {
  expect(didWebFor("localhost:3000")).toBe("did:web:localhost%3A3000");
  expect(webHostOf("did:web:localhost%3A3000")).toBe("localhost:3000");
  expect(webHostOf("did:plc:abc")).toBeNull();
  expect(webHostOf("did:web:example.com:users:alice")).toBeNull();
  expect(hostOfUrl("https://Birbhouse1.happyproto.at/")).toBe("birbhouse1.happyproto.at");
  expect(hostOfUrl("not a url")).toBeNull();
});

test("a server's word on reach is taken as it is (hv#623)", () => {
  const checks = checksOf(host, good, { ok: false, problem: "api.acme.dev doesn't reach this instance yet." });
  expect(checks[3]!.ok).toBe(false);
  expect(checks[3]!.problem).toBe("api.acme.dev doesn't reach this instance yet.");
  expect(checksOf(host, good, { ok: true })[3]!.ok).toBe(true);
});

test("no service yet is said, but doesn't hold Finish (spaces-fix, Dec 3)", async () => {
  const { checksPass } = await import("./didWebChecks");
  const checks = checksOf(host, { ...good, service: [] }, { ok: true });
  expect(checks.find((c) => c.key === "service")!.ok).toBe(false);
  expect(checksPass(checks)).toBe(true);
  expect(checksPass(checksOf(host, { ...good, verificationMethod: [] }, { ok: true }))).toBe(false);
});

test("setup finishes anyway where the host doesn't hold the instance to https (parity audit, Dec 23)", () => {
  const failing: DidWebCheck[] = [{ key: "reachable", label: "Served on the domain", ok: false }];
  expect(finishable(failing, false)).toBe("anyway");
  expect(finishable(null, false)).toBe("anyway");
  expect(finishable(failing, true)).toBeNull();
  expect(finishable([{ ...failing[0]!, ok: true }], true)).toBe("finish");
});
