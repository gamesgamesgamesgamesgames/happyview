import type { BackfillFailures as Failures } from "../../data/api";
import { formatCount } from "../../format";

/** HappyView's failure kinds, in words (GET /admin/backfill/{id}/errors). */
export const FAILURE_KINDS: Record<string, string> = {
  dns_failure: "DNS failures",
  connection_failed: "connections refused",
  timeout: "timeouts",
  pds_server_error: "data server errors",
  rate_limited: "rate limited",
  did_doc_not_found: "DID documents not found",
  did_doc_forbidden: "DID documents refused",
  did_doc_invalid: "invalid DID documents",
  repo_not_found: "repos not found",
  repo_deactivated: "deactivated accounts",
  repo_takendown: "taken-down accounts",
  replay_block: "archive blocks",
  other: "other errors",
};
export const kindLabel = (kind: string) => FAILURE_KINDS[kind] ?? kind.replace(/_/g, " ");

const AND = new Intl.ListFormat("en", { type: "conjunction" });
const counted = (list: Failures["counts"]) => AND.format(list.map((c) => `${formatCount(c.count)} ${kindLabel(c.kind)}`));

/**
 * What a retry would take, from the instance's own counts: the retryable
 * kinds, how many, what they are (blocks for a replay's archive blocks,
 * else repos), and what stays behind.
 */
export function retryPlan(failures: Failures): { kinds: string[]; count: number; noun: string; words: string; left: string } {
  const retryable = failures.counts.filter((c) => c.retryable && c.count > 0);
  const count = retryable.reduce((n, c) => n + c.count, 0);
  const blocks = retryable.length > 0 && retryable.every((c) => c.kind === "replay_block");
  return {
    kinds: retryable.map((c) => c.kind),
    count,
    noun: blocks ? (count === 1 ? "block" : "blocks") : count === 1 ? "repo" : "repos",
    words: counted(retryable),
    left: counted(failures.counts.filter((c) => !c.retryable && c.count > 0)),
  };
}
