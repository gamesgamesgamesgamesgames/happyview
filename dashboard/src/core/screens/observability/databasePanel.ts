import { openDialog } from "@happyview/design-system/behaviors";
import type { DatabaseStatus } from "../../data/types";
import { badge, settingRow, timestamp } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { button, h, loading, redraw, skeleton } from "../../dom/h";
import { policy } from "../../dom/host";
import { failed, resource } from "../../dom/resource";
import { formatBytes, formatCount, formatDuration } from "../../format";
import type { CoreInstance } from "../../shell/instance";
import { diskShares, vacuumNeeds, vacuumState } from "./health";

const muted = (text: string) => h("span", { class: "hv-muted" }, text);
const mono = (text: string) => h("span", { class: "hv-mono" }, text);

/** One bar for the database's room to grow: solid for the database, outlined for the WAL, the track for what's free. */
function diskBar(disk: NonNullable<DatabaseStatus["disk"]>, wal: boolean): HTMLElement | null {
  const shares = diskShares(disk, wal);
  if (!shares) return null;
  const pct = (n: number) => `${Math.min(100, Math.max(0, n * 100))}%`;
  const parts = [`database ${formatBytes(disk.dbBytes)}`, wal ? `write-ahead log ${formatBytes(disk.walBytes)}` : null, `free ${formatBytes(disk.dbFree!)}`].filter(Boolean);
  return h(
    "figure",
    { class: "hv-disk" },
    h(
      "div",
      { class: "hv-disk-bar", role: "img", "aria-label": `The database, its write-ahead log and the free space beside them: ${parts.join(", ")}` },
      h("span", { class: "hv-disk-db", style: { width: pct(shares.db) } }),
      wal && shares.wal > 0 && h("span", { class: "hv-disk-wal", style: { width: pct(shares.wal) } }),
    ),
    h(
      "figcaption",
      { class: "hv-disk-key", "aria-hidden": "true" },
      h("span", null, h("i", { class: "hv-disk-swatch hv-disk-swatch--db" }), `database ${formatBytes(disk.dbBytes)}`),
      wal && h("span", null, h("i", { class: "hv-disk-swatch hv-disk-swatch--wal" }), `write-ahead log ${formatBytes(disk.walBytes)}`),
      h("span", null, h("i", { class: "hv-disk-swatch" }), `free ${formatBytes(disk.dbFree!)}`),
    ),
  );
}

/**
 * Observability › Database (GET /admin/database/status, /admin/settings/db-info):
 * size, write-ahead log, free space, checkpoints, connection pools, and the
 * one-time SQLite vacuum, armed for the next startup.
 */
export function databasePanel(panel: HTMLElement, { api }: CoreInstance, signal: AbortSignal): void {
  const slot = panel.querySelector<HTMLElement>("[data-slot=database]")!;
  const arming = panel.querySelector<HTMLDialogElement>("#vacuum-arm")!;
  const status = resource(() => api.getDatabaseStatus(), () => draw(), signal);
  const pools = resource(() => api.getDbInfo(), () => draw(), signal);
  let busy = false;
  let failure: string | null = null;

  const disarm = async () => {
    busy = true;
    failure = null;
    draw();
    try {
      await api.scheduleVacuum(false);
      status.reload();
    } catch (cause) {
      failure = cause instanceof Error ? cause.message : "That didn't work. Try again.";
    } finally {
      busy = false;
      draw();
    }
  };

  function draw(): void {
    const state = status.get();
    if (state.status === "loading") return redraw(slot, skeleton("Loading the database…", 4));
    if (state.status === "error") return redraw(slot, failed("the database", state, status.reload));
    const db = state.data;
    const { armed, blocked, done } = vacuumState(db);
    const sqlite = db.backend === "sqlite";
    const p = pools.get();
    let action: HTMLButtonElement;
    if (armed) {
      action = button({ "data-keep": "vacuum", onclick: () => !busy && void disarm() }, "Cancel the vacuum");
      if (busy) loading(action, true);
    } else {
      action = button(
        { "data-keep": "vacuum", disabled: Boolean(blocked), "aria-describedby": blocked ? "vacuum-blocked" : undefined, onclick: () => openDialog(arming, action) },
        "Schedule a vacuum",
      );
    }
    arming.querySelector("[data-slot=vacuum-needs]")!.textContent =
      `SQLite rebuilds the database into a new file before the instance starts serving, so the next start takes longer. It needs ${db.disk ? vacuumNeeds(db.disk) : "twice the database's size free"}. Nothing restarts the instance now: ${policy().plans ? "an upgrade, a plan change, or a restart" : "an upgrade or a restart"} does.`;
    redraw(
      slot,
      h(
        "div",
        { class: "hv-stack" },
        h(
          "section",
          { class: "hv-section", "aria-labelledby": "db-heading" },
          h("h2", { id: "db-heading", class: "hv-section-title" }, "database"),
          db.disk && diskBar(db.disk, sqlite),
          settingRow("Backend", [db.backend]),
          db.disk && [
            settingRow("Size", [formatBytes(db.disk.dbBytes)], [mono(db.disk.dbPath)]),
            sqlite && settingRow("Write-ahead log", [formatBytes(db.disk.walBytes)]),
            settingRow("Free space", [db.disk.dbFree === null ? muted("unknown") : formatBytes(db.disk.dbFree)]),
            !db.disk.sameFilesystem && settingRow("Free for temp files", [db.disk.tempFree === null ? muted("unknown") : formatBytes(db.disk.tempFree)], [mono(db.disk.tempPath)]),
          ],
          db.pluginSqlMode && settingRow("Plugin SQL", [db.pluginSqlMode]),
        ),
        p.status === "ready" &&
          h(
            "section",
            { class: "hv-section", "aria-labelledby": "pools-heading" },
            h("h2", { id: "pools-heading", class: "hv-section-title" }, "connections"),
            settingRow("Main pool", [formatCount(p.data.mainPoolSize)]),
            settingRow("Backfill pool", [formatCount(p.data.backfillPoolSize)]),
            p.data.serverMaxConnections !== null && settingRow("Server maximum", [formatCount(p.data.serverMaxConnections)]),
            p.data.restartRecommended && h("p", { class: "hv-notice", role: "note" }, "Concurrency settings changed. A restart resizes the pools."),
          ),
        sqlite &&
          h(
            "section",
            { class: "hv-section", "aria-labelledby": "checkpoint-heading" },
            h("h2", { id: "checkpoint-heading", class: "hv-section-title" }, "checkpoints"),
            settingRow("Every", [db.checkpointIntervalSecs ? formatDuration(db.checkpointIntervalSecs * 1000) : muted("off")]),
            settingRow("Or at a WAL of", [db.walCheckpointBytes ? formatBytes(db.walCheckpointBytes) : muted("off")]),
            db.checkpoint
              ? settingRow(
                  "Last run",
                  [timestamp(db.checkpoint.at, true)],
                  [
                    `${formatCount(db.checkpoint.checkpointedFrames)} of ${formatCount(db.checkpoint.walFrames)} frames copied${db.checkpoint.busy ? "; held up by a reader or writer" : ""}`,
                  ],
                )
              : settingRow("Last run", [muted("not since the last start")]),
          ),
        sqlite &&
          h(
            "section",
            { class: "hv-section", "aria-labelledby": "vacuum-heading" },
            h("h2", { id: "vacuum-heading", class: "hv-section-title" }, "vacuum"),
            settingRow("Next startup", [armed ? badge("vacuum scheduled", "warning") : muted("nothing scheduled")]),
            db.vacuum?.attemptStartedAt &&
              !db.vacuum.completedAt &&
              settingRow("Interrupted", [timestamp(db.vacuum.attemptStartedAt)], ["A vacuum started and didn't finish. The database file is the one from before it."]),
            db.vacuum?.lastResult &&
              settingRow(
                "Last run",
                [timestamp(db.vacuum.lastResult.at)],
                [db.vacuum.lastResult.error ? h("span", null, db.vacuum.lastResult.error) : `${formatBytes(db.vacuum.lastResult.reclaimed)} reclaimed`],
              ),
            done && !armed && h("p", { class: "hv-sub" }, "This database has been vacuumed, so it gives space back on its own. Another vacuum wouldn't reclaim more."),
            blocked && h("p", { id: "vacuum-blocked", class: "hv-notice hv-notice--danger", role: "note" }, blocked),
            failure && h("p", { class: "hv-field-error", role: "alert" }, failure),
            h("div", { class: "hv-section-actions" }, action),
          ),
      ),
    );
  }

  confirming(
    arming,
    async () => {
      await api.scheduleVacuum(true);
      status.reload();
    },
    {},
    signal,
  );
  draw();
}
