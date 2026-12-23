import type { ListPageQuery } from "../../data/api";
import type { LinkedRepo } from "../../data/types";
import { devLoopback, safeUrl } from "../../safeUrl";
import type { FilterDef, ListState, SortField } from "@happyview/design-system/behaviors";

export const STATUS_TONES: Record<string, "success" | "neutral" | "warning"> = { active: "success", pending: "neutral", needs_reauth: "warning" };
export const STATUS_LABELS: Record<string, string> = { active: "active", pending: "pending", needs_reauth: "needs sign-in" };

/** Invite lifetimes the API allows (60 seconds to 30 days), in seconds. */
export const INVITE_LIFETIMES = [
  { value: String(24 * 3600), label: "1 day" },
  { value: String(7 * 24 * 3600), label: "7 days" },
  { value: String(30 * 24 * 3600), label: "30 days" },
];

/**
 * The URL to send the browser to, or a refusal. It comes from the instance,
 * so anything but https (a javascript: or data: URL, say) is refused rather
 * than opened with the dashboard's origin.
 */
export function safeAuthorizeUrl(url: string, allowLoopbackHttp = devLoopback()): string {
  const safe = safeUrl(url, { allowLoopbackHttp });
  if (!safe) throw new Error("The instance sent an authorization address that isn't an https URL, so it wasn't opened.");
  return safe;
}

/** A grant's name in a sentence: its handle, its DID, or "the open grant". */
export const grantName = (repo: Pick<LinkedRepo, "handle" | "did">) => repo.handle ?? repo.did ?? "the open grant";

const repoTime = (iso: string | null) => (iso ? Date.parse(iso) : undefined);

export const REPO_SORTS: SortField<LinkedRepo>[] = [
  { id: "handle", label: "Handle", get: (r) => r.handle ?? undefined },
  { id: "status", label: "Status", get: (r) => r.status },
  { id: "created", label: "Created", get: (r) => repoTime(r.createdAt) },
  { id: "authorized", label: "Authorized", get: (r) => repoTime(r.authorizedAt) },
  { id: "refreshed", label: "Last refreshed", get: (r) => repoTime(r.lastRefreshedAt) },
];

export const REPO_FILTERS: FilterDef<LinkedRepo>[] = [
  {
    kind: "choice",
    id: "status",
    label: "Status",
    options: [
      { value: "pending", label: "Pending" },
      { value: "active", label: "Active" },
      { value: "needs_reauth", label: "Needs sign-in" },
    ],
    get: (r) => r.status,
  },
  { kind: "dates", id: "created", label: "Created", get: (r) => r.createdAt },
  { kind: "dates", id: "authorized", label: "Authorized", get: (r) => r.authorizedAt ?? undefined },
];

export function matchesRepo(r: LinkedRepo, query: string): boolean {
  const q = query.trim().toLowerCase();
  return !q || [r.handle ?? "", r.did ?? "", r.reason ?? ""].some((v) => v.toLowerCase().includes(q));
}

/** What the instance is asked for once it pages the list (happyview#612). */
export function repoQuery(query: string, list: ListState): ListPageQuery {
  return {
    q: query.trim() || undefined,
    filters: { status: list.filters.status?.choice },
    sort: ({ handle: "handle", status: "status", created: "created_at", authorized: "authorized_at", refreshed: "last_refreshed_at" } as Record<string, string>)[list.sort] ?? "created_at",
    dir: list.descending ? "desc" : "asc",
  };
}
