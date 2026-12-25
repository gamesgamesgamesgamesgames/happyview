import type { DatabaseStatus, JetstreamStatus } from "../../data/types";
import { formatBytes } from "../../format";
import type { ObservabilityTab } from "../../routes";

export const OBSERVABILITY_TAB_LABELS: Record<ObservabilityTab, string> = {
  pipeline: "Pipeline",
  events: "Events",
  database: "Database",
  compression: "Record Compression",
  jetstream: "Jetstream",
};

/** Whether a query carries the event log's filters: a link from before Pipeline took the bare address. */
export const carriesEventFilters = (query: URLSearchParams) => ["q", "severity", "category", "when", "from", "to"].some((k) => query.has(k));

/**
 * The free space a vacuum needs, as HappyView's feasibility check counts it:
 * 2.2 × (database + WAL) on one filesystem, or 1.2 × on each when the temp
 * directory is elsewhere.
 */
export function vacuumNeeds(disk: NonNullable<DatabaseStatus["disk"]>): string {
  const total = disk.dbBytes + disk.walBytes;
  return disk.sameFilesystem
    ? `${formatBytes(total * 2.2)} free on ${disk.dbPath}`
    : `${formatBytes(total * 1.2)} free on ${disk.dbPath} and ${formatBytes(total * 1.2)} on ${disk.tempPath}`;
}

/** The database, its write-ahead log and the free space beside them, as shares of the three together. Undefined when free space is unknown. */
export function diskShares(disk: NonNullable<DatabaseStatus["disk"]>, wal: boolean): { db: number; wal: number; free: number } | undefined {
  if (disk.dbFree === null) return undefined;
  const w = wal ? disk.walBytes : 0;
  const total = disk.dbBytes + w + disk.dbFree;
  if (total <= 0) return undefined;
  return { db: disk.dbBytes / total, wal: w / total, free: disk.dbFree / total };
}

/** Whether a vacuum is armed, why it can't run if it can't, and whether one has already run. */
export function vacuumState(status: DatabaseStatus): { armed: boolean; blocked: string | null; done: boolean } {
  const armed = Boolean(status.vacuum?.requestedAt);
  const f = status.feasibility;
  const blocked =
    f?.status === "insufficient"
      ? `It needs ${formatBytes(f.needed)} free on ${f.path}; ${formatBytes(f.available)} is.`
      : f?.status === "unknown"
        ? `Free space on ${f.path} couldn't be measured, so it won't run.`
        : f?.status === "ok"
          ? null
          : "This instance didn't say how much free space there is, so a vacuum can't be scheduled.";
  return { armed, blocked, done: Boolean(status.vacuum?.completedAt) };
}

/** A worker that has held one event this long is probably retrying it. */
export const STUCK_AFTER_MS = 60_000;

/** One row per Jetstream worker: queue depth and how long it has held its event. */
export function workerRows(status: JetstreamStatus): { worker: number; queued: number; busyMs: number | null; stuck: boolean }[] {
  return status.workerQueueDepths.map((queued, i) => {
    const since = status.workerBusySinceMs[i] ?? null;
    const busyMs = since === null ? null : status.nowMs - since;
    return { worker: i + 1, queued, busyMs, stuck: busyMs !== null && busyMs >= STUCK_AFTER_MS };
  });
}
