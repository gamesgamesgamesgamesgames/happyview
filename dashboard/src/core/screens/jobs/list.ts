import type { Job } from "../../data/types";
import type { FilterDef, SortField } from "@happyview/design-system/behaviors";

export const STATUSES = ["pending", "running", "paused", "completed", "failed", "cancelled"] as const;

const time = (iso: string | null) => (iso ? Date.parse(iso) : undefined);

/** What a page of jobs sorts on: client-side, within the page the API returned (newest first). */
export const JOB_SORTS: SortField<Job>[] = [
  { id: "created", label: "Created", get: (j) => time(j.createdAt) },
  { id: "started", label: "Started", get: (j) => time(j.startedAt) },
  { id: "completed", label: "Finished", get: (j) => time(j.completedAt) },
  { id: "type", label: "Type", get: (j) => j.type },
  { id: "status", label: "Status", get: (j) => j.status },
];

export function jobFilters(jobs: Job[], chosen?: string): FilterDef<Job>[] {
  // The instance filters on type (happyview#613): the one chosen stays offered when its page holds none.
  const types = [...new Set([...jobs.map((j) => j.type), "happyview.backfill", ...(chosen ? [chosen] : [])])].sort();
  return [
    { kind: "choice", id: "type", label: "Type", options: types.map((t) => ({ value: t, label: t })), get: (j) => j.type },
    { kind: "dates", id: "created", label: "Created", get: (j) => j.createdAt },
    { kind: "dates", id: "started", label: "Started", get: (j) => j.startedAt ?? undefined },
    { kind: "dates", id: "completed", label: "Finished", get: (j) => j.completedAt ?? undefined },
  ];
}
