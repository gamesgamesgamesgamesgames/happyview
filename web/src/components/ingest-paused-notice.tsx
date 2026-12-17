"use client";

import { useEffect, useState } from "react";

import { LifecycleNotice } from "@/components/plugin-lifecycle";
import { getIngest, type IngestStatus } from "@/lib/api";

/** Says so while `INGEST_PAUSED` holds ingest off. */
export function IngestPausedNotice() {
  const [ingest, setIngest] = useState<IngestStatus | null>(null);

  useEffect(() => {
    let cancelled = false;
    getIngest()
      .then((status) => {
        if (!cancelled) setIngest(status);
      })
      .catch(() => {
        // An older server, or a caller without stats:read: say nothing.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  if (!ingest?.paused) return null;

  return (
    <section
      aria-label="Ingest paused"
      className="px-4 pt-4 md:px-6"
      data-testid="ingest-paused-notice"
    >
      <LifecycleNotice tone="warning" title="Ingest is paused">
        {ingest.reason === "invalid_value"
          ? "INGEST_PAUSED is set to something other than true or false, so ingest stays paused until it's fixed and the server restarts."
          : "No new records are ingested and no backfill runs until it resumes. Everything already stored is still served."}
      </LifecycleNotice>
    </section>
  );
}
