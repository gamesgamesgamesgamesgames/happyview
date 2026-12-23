import { AdminApiError, type PlanAction, type PlanLimit } from "../data/api";
import { h, type Child } from "./h";
import { linkified } from "./host";

/**
 * A thrown error's words, as core's ErrorMessage shows them: the host's
 * links in them, the server's detail after them, and a plan limit's upgrade
 * link.
 */
export function errorWords(error: unknown): Child[] {
  const text = error instanceof Error ? error.message : "That didn't work. Try again.";
  const carried = error instanceof Error ? (error as Error & { detail?: unknown }).detail : undefined;
  const action = error instanceof AdminApiError ? error.planLimit?.action : undefined;
  return [
    linkified(text),
    typeof carried === "string" && carried && h("span", { class: "hv-muted" }, ` ${carried}`),
    action && [
      " ",
      upgradeLink(action),
    ],
  ];
}

/** A refusal outside a dialog: the plain words, the server's detail beside them. */
export const refusal = (error: unknown) => (error ? h("p", { class: "hv-field-error", role: "alert" }, errorWords(error)) : null);

/** A plan limit's upgrade link, opening in a new tab. */
export const upgradeLink = (action: PlanAction) =>
  h("a", { class: "hv-upgrade-link", href: action.url, target: "_blank", rel: "noreferrer" }, action.label, h("span", { class: "hv-visually-hidden" }, " (opens in a new tab)"));

/** Whether a count sits at or above a plan cap the instance has named. */
export function atCap(limit: PlanLimit | undefined, count: number): boolean {
  return limit?.max !== undefined && count >= limit.max;
}

/** The retention settings a plan caps (HappyView's CEILED_RETENTION_SETTINGS). */
const RETENTION_SETTINGS = new Set(["event_log_retention_days", "backfill_retention_days"]);

/** Whether a retention setting keeps more than the plan's known cap; 0 is forever. */
export function overRetention(key: string, value: string, limit: PlanLimit | undefined): boolean {
  if (!RETENTION_SETTINGS.has(key) || limit?.max === undefined || !/^\d+$/.test(value.trim())) return false;
  const days = Number(value);
  return days === 0 || days > limit.max;
}
