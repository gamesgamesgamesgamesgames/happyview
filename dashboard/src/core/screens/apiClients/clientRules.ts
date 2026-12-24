import type { ListPageQuery } from "../../data/api";
import type { ApiClient, ApiClientInput, OAuthKey, RateLimit } from "../../data/types";
import { formatCount, plural } from "../../format";
import type { FilterDef, ListState, SortField } from "@happyview/design-system/behaviors";

export const BLANK_CLIENT = {
  name: "",
  type: "confidential" as ApiClientInput["type"],
  clientIdUrl: "",
  clientUri: "",
  redirects: "",
  /** A public client's allowed origins, a line each. */
  origins: "",
  scopes: "",
  /** Whose app it is: null until the admin chooses (Trezy, HAP-547 S6: no default). */
  spaceConsent: null as boolean | null,
  /** HAP-460: on with the instance default, on with its own bucket, or off. */
  rateMode: "default" as RateLimit["mode"],
  /** Kept while another mode is chosen, so switching back restores them. */
  capacity: "",
  refill: "",
};
export type ClientForm = typeof BLANK_CLIENT;

/** How a client is limited now. A release without the switch is always on. */
export function rateModeOf(client: Pick<ApiClient, "rateLimitEnabled" | "rateLimitCapacity" | "rateLimitRefill">): RateLimit["mode"] {
  if (client.rateLimitEnabled === false) return "off";
  return client.rateLimitCapacity !== null && client.rateLimitRefill !== null ? "custom" : "default";
}

/**
 * The form for editing a client, or for registering a copy of it. A copy
 * mirrors every field but the metadata URL, which must be unique
 * (as HappyView's own Duplicate does), and is named "(copy)".
 */
export function formFrom(client: ApiClient, as: "edit" | "duplicate"): ClientForm {
  return {
    name: as === "duplicate" ? `${client.name} (copy)` : client.name,
    type: client.type ?? "confidential",
    clientIdUrl: as === "duplicate" ? "" : client.clientIdUrl,
    clientUri: client.clientUri,
    redirects: (client.redirectUris ?? []).join("\n"),
    origins: (client.allowedOrigins ?? []).join("\n"),
    scopes: client.scopes,
    spaceConsent: client.spaceConsent ?? null,
    rateMode: rateModeOf(client),
    capacity: client.rateLimitCapacity === null ? "" : String(client.rateLimitCapacity),
    refill: client.rateLimitRefill === null ? "" : String(client.rateLimitRefill),
  };
}

/** The form's rate limit, or what's wrong with it. */
export function rateLimitOf(form: Pick<ClientForm, "rateMode" | "capacity" | "refill">): RateLimit | string {
  if (form.rateMode !== "custom") return { mode: form.rateMode };
  const capacity = Number(form.capacity);
  const refill = Number(form.refill);
  if (!form.capacity.trim() || !Number.isInteger(capacity) || capacity < 1) return "Set a bucket size of at least 1 token.";
  if (!form.refill.trim() || !Number.isFinite(refill) || refill <= 0) return "Set a refill rate above 0 tokens a second.";
  return { mode: "custom", capacity, refill };
}

export const sameLimit = (a: RateLimit, b: RateLimit) =>
  a.mode === b.mode && (a.mode !== "custom" || (b.mode === "custom" && a.capacity === b.capacity && a.refill === b.refill));

/** HappyView's guide to signing in with PKCE as a public client. */
export const PKCE_DOCS = "https://happyview.dev/docs/reference/authentication#api-clients-confidential-vs-public";

/** HappyView's guide to the polyfill permission set. */
export const POLYFILL_CONSENT_DOCS = "https://happyview.dev/docs/guides/spaces/polyfill-consent";

export const CONSENT_LABEL = "Require user consent for HappyView-held spaces";

/** HappyView's guide to permission sets, which grant less than transition:generic. */
export const PERMISSION_SETS_DOCS = "https://happyview.dev/docs/guides/api-clients#permission-sets";

const scopeList = (scopes: string) => scopes.split(/\s+/).filter(Boolean);

/** The scopes as sent: `atproto` is always one of them, first. */
export const withAtproto = (scopes: string): string => ["atproto", ...scopeList(scopes).filter((s) => s !== "atproto")].join(" ");

/** Whether the scopes ask for transition:generic, which writes to any collection. */
export const asksGeneric = (scopes: string): boolean => scopeList(scopes).includes("transition:generic");

/**
 * What's wrong with a new client's form, or null. The metadata and home
 * URLs must be web addresses, https only where the host says so.
 * Redirects are left to the instance: a native app redirects to its own
 * scheme or a loopback address, and a client that never signs anyone in
 * has none.
 */
export function clientProblem(form: ClientForm, { editing = false, httpsOnly = false }: { editing?: boolean; httpsOnly?: boolean } = {}): string | null {
  if (!form.name.trim()) return "Name the client.";
  const web = httpsOnly ? /^https:\/\/\S+$/ : /^https?:\/\/\S+$/;
  const bad = (editing ? [form.clientUri] : [form.clientIdUrl, form.clientUri]).find((url) => !web.test(url.trim()));
  if (bad !== undefined) return `${bad.trim() || "Each URL"} needs to be ${httpsOnly ? "an https" : "an https or http"} URL.`;
  const limit = rateLimitOf(form);
  return typeof limit === "string" ? limit : null;
}

/** A client's rate limit in a line, or null when it uses the instance's. */
export function rateLimitLine(client: Pick<ApiClient, "rateLimitCapacity" | "rateLimitRefill" | "rateLimitEnabled">): string | null {
  if (client.rateLimitEnabled === false) return "no limit";
  if (client.rateLimitCapacity === null && client.rateLimitRefill === null) return null;
  const capacity = client.rateLimitCapacity === null ? "default capacity" : `${formatCount(client.rateLimitCapacity)} tokens`;
  const refill = client.rateLimitRefill === null ? "default refill" : `${client.rateLimitRefill}/s`;
  return `${capacity}, ${refill}`;
}

/** Whether editing a client changes its allowed origins: a public client's, where the listing has them. */
export function editsOrigins(client: Pick<ApiClient, "type" | "allowedOrigins">): boolean {
  return client.type === "public" && client.allowedOrigins !== undefined;
}

/** The redirect rows the form edits, from its text: one a line, and an empty row last to type the next into. */
export function redirectRows(text: string): string[] {
  const rows = text.split("\n");
  return rows[rows.length - 1] === "" ? rows : [...rows, ""];
}

const time = (iso: string | null | undefined) => (iso ? Date.parse(iso) : undefined);

export const CLIENT_SORTS: SortField<ApiClient>[] = [
  { id: "name", label: "Name", get: (c) => c.name.toLowerCase() },
  { id: "type", label: "Type", get: (c) => c.type },
  { id: "created", label: "Created", get: (c) => time(c.createdAt) },
];

export const CLIENT_FILTERS: FilterDef<ApiClient>[] = [
  {
    kind: "choice",
    id: "type",
    label: "Type",
    options: [
      { value: "public", label: "Public" },
      { value: "confidential", label: "Confidential" },
    ],
    get: (c) => c.type,
  },
  {
    kind: "choice",
    id: "status",
    label: "Status",
    options: [
      { value: "active", label: "Active" },
      { value: "disabled", label: "Disabled" },
    ],
    get: (c) => (c.active ? "active" : "disabled"),
  },
  { kind: "dates", id: "created", label: "Created", get: (c) => c.createdAt },
];

/** The search, here: what the instance searches (happyview#612), the owner DID aside. */
export function matchesClient(c: ApiClient, query: string): boolean {
  const q = query.trim().toLowerCase();
  return !q || [c.name, c.key, c.clientIdUrl, c.clientUri].some((v) => v.toLowerCase().includes(q));
}

/** What the instance is asked for once it pages the list. */
export function clientQuery(query: string, list: ListState): ListPageQuery {
  const status = list.filters.status?.choice;
  return {
    q: query.trim() || undefined,
    filters: { client_type: list.filters.type?.choice, active: status ? String(status === "active") : undefined },
    sort: ({ name: "name", type: "client_type", created: "created_at" } as Record<string, string>)[list.sort] ?? "name",
    dir: list.descending ? "desc" : "asc",
  };
}

/** What the client sheet shows: the client, its secrets, or its signing keys. */
export type ClientView = "details" | "secrets" | "signing";

/** The views a client has: secrets are a confidential client's, and the built-in client has neither. */
export function clientViews(client: Pick<ApiClient, "builtin" | "type">): ClientView[] {
  if (client.builtin) return ["details"];
  return client.type === "confidential" ? ["details", "secrets", "signing"] : ["details", "signing"];
}

export const CLIENT_VIEW_LABELS: Record<ClientView, string> = { details: "Details", secrets: "Secrets", signing: "Signing keys" };

export const SECRET_LABEL_MAX = 100;

/** After a revoke: how many secrets still work, or that none do. */
export function secretsLeftNote(clientName: string, active: number): string {
  if (active === 0) return `${clientName} has no working secret left. Add one before anything needs to authenticate.`;
  return `${plural(active, "secret")} still ${active === 1 ? "works" : "work"}.`;
}

/** The three fields the app's metadata document must carry, as HappyView expects them. */
export function publishFields(jwksUri: string): string {
  return JSON.stringify({ token_endpoint_auth_method: "private_key_jwt", token_endpoint_auth_signing_alg: "ES256", jwks_uri: jwksUri }, null, 2);
}

/** The keys that are still published. */
export const liveKeys = (keys: OAuthKey[]) => keys.filter((k) => k.status !== "revoked");
