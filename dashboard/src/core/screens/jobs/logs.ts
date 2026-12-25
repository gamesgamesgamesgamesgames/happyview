import type { AdminApi } from "../../data/api";
import type { JobLog } from "../../data/types";
import { h, redraw, skeleton } from "../../dom/h";
import { loadMore } from "../../dom/paged";
import { logTime } from "./logTime";

const POLL_MS = 3000;

const logLine = (log: JobLog) =>
  h(
    "span",
    { class: "hv-code-line", "data-mark": log.level === "error" ? "error" : log.level === "warn" ? "warning" : undefined },
    h("time", { class: "hv-code-gutter hv-job-log-time", datetime: log.at, title: log.at }, logTime(log.at)),
    h("span", { class: "hv-job-log-level", "data-level": log.level }, log.level.toUpperCase()),
    log.message,
    "\n",
  );

const lineCount = (n: number) => `${n} ${n === 1 ? "line" : "lines"}`;

/** Log lines as code: each line's time and level, warnings and errors marked. */
export function logLines(logs: JobLog[], label: string): HTMLElement {
  const pre = h("pre", { tabindex: "0" }, h("code", null, logs.map(logLine)));
  return h("figure", { class: "hv-code hv-job-logs" }, h("figcaption", { class: "hv-code-head" }, label), pre);
}

/**
 * What the job's script logged (GET /admin/jobs/{id}/logs), oldest first,
 * in `section`. Read again every few seconds while the job is active and
 * the tab visible, asking only for lines after the last one shown, which
 * are added to those already drawn; the lines stay scrolled to the end
 * unless the reader scrolled up.
 */
export function jobLogs(slot: HTMLElement, api: AdminApi, jobId: string, signal: AbortSignal): (active: boolean) => void {
  let logs: JobLog[] = [];
  let more: string | null = null;
  let state: "loading" | "ready" | "error" = "loading";
  let loadingMore = false;
  let moreError: string | undefined;
  let last: string | undefined;
  let active = false;
  let pinned = true;
  let timer: ReturnType<typeof setInterval> | undefined;

  const fetchAfter = async (after: string | undefined): Promise<{ cursor: string | null; added: JobLog[] }> => {
    const page = await api.getJobLogs(jobId, { after });
    if (signal.aborted) return { cursor: more, added: [] };
    if (page.logs.length) last = page.logs[page.logs.length - 1]!.id;
    const seen = new Set(logs.map((l) => l.id));
    const added = page.logs.filter((l) => !seen.has(l.id));
    logs = [...logs, ...added];
    return { cursor: page.cursor ?? null, added };
  };

  /** New lines onto those drawn, if any are; false when there's nothing to add them to. */
  const append = (added: JobLog[]): boolean => {
    const code = slot.querySelector("pre > code");
    const pre = code?.parentElement;
    if (!code || !pre) return false;
    code.append(...added.map(logLine));
    slot.querySelector("figcaption")!.textContent = lineCount(logs.length);
    if (pinned) pre.scrollTop = pre.scrollHeight;
    return true;
  };

  function draw(): void {
    const before = slot.querySelector("pre");
    const top = before?.scrollTop ?? 0;
    redraw(slot, [
      state === "loading"
        ? skeleton("Loading logs…", 3)
        : state === "error"
          ? h("p", { class: "hv-error", role: "alert" }, "The logs didn't load.")
          : logs.length === 0
            ? h("p", { class: "hv-muted" }, active ? "Nothing logged yet." : "Nothing logged.")
            : logLines(logs, lineCount(logs.length)),
      state === "ready" &&
        loadMore(
          {
            paged: () => true,
            cursor: () => more,
            loadingMore: () => loadingMore,
            moreError: () => moreError,
            loadMore: async () => {
              loadingMore = true;
              moreError = undefined;
              draw();
              try {
                more = (await fetchAfter(more ?? undefined)).cursor;
              } catch (cause) {
                moreError = cause instanceof Error ? cause.message : "Couldn't load more.";
              } finally {
                loadingMore = false;
                draw();
              }
            },
          },
          "job-logs-more",
        ),
    ]);
    const pre = slot.querySelector("pre");
    if (!pre) return;
    pre.scrollTop = pinned ? pre.scrollHeight : top;
    pre.addEventListener("scroll", () => (pinned = pre.scrollHeight - pre.scrollTop - pre.clientHeight < 8));
  }

  const poll = () =>
    void fetchAfter(last).then(
      ({ cursor, added }) => {
        const paged = cursor !== more;
        more = cursor;
        if (paged || (added.length > 0 && !append(added))) draw();
      },
      () => {},
    );
  const stop = () => {
    if (timer !== undefined) clearInterval(timer);
    timer = undefined;
  };
  const watch = () => {
    stop();
    if (active && state === "ready" && !more && document.visibilityState !== "hidden") timer = setInterval(poll, POLL_MS);
  };
  document.addEventListener(
    "visibilitychange",
    () => {
      if (document.visibilityState === "hidden") return stop();
      if (active && state === "ready" && !more) poll();
      watch();
    },
    { signal },
  );
  signal.addEventListener("abort", stop);

  fetchAfter(undefined).then(
    ({ cursor }) => {
      more = cursor;
      state = "ready";
      draw();
      watch();
    },
    () => {
      if (signal.aborted) return;
      state = "error";
      draw();
    },
  );
  draw();
  return (now) => {
    if (now === active) return;
    active = now;
    draw();
    watch();
  };
}
