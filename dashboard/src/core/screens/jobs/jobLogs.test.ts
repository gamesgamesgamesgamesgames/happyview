import { describe, expect, test } from "bun:test";
import { createFixtureAdapter, FAILED_JOB_ID } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import type { AdminApi } from "../../data/api";
import type { JobLog } from "../../data/types";
import { withDom } from "../../testing/dom";
import { jobLogs, logLines } from "./logs";

withDom();

describe("job logs through the adapter", () => {
  test("reads GET /admin/jobs/{id}/logs, and asks for lines after a given one", async () => {
    const paths: string[] = [];
    const api = createHappyViewAdapter({
      send: async ({ path, query }: AdminRequest) => {
        paths.push(`${path}?${query}`);
        return new Response(
          JSON.stringify({
            logs: [{ id: "l1", jobId: "j 1", level: "warn", message: "slow", createdAt: "2026-12-14T10:00:00Z" }],
            cursor: "l1",
          }),
          { status: 200 },
        );
      },
    });
    expect(await api.getJobLogs("j 1")).toEqual({
      logs: [{ id: "l1", level: "warn", message: "slow", at: "2026-12-14T10:00:00Z" }],
      cursor: "l1",
    });
    await api.getJobLogs("j 1", { after: "l1", limit: 50 });
    expect(paths).toEqual(["/admin/jobs/j%201/logs?limit=500", "/admin/jobs/j%201/logs?limit=50&cursor=l1"]);
  });
});

describe("job logs (fixtures)", () => {
  test("pages forward from a line's id, and a job that logged nothing has no lines", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const first = await api.getJobLogs(FAILED_JOB_ID, { limit: 2 });
    expect(first.logs.map((l) => l.id)).toEqual(["log-1", "log-2"]);
    expect(first.cursor).toBe("log-2");
    const rest = await api.getJobLogs(FAILED_JOB_ID, { after: first.cursor! });
    expect(rest.logs.map((l) => l.level)).toEqual(["warn", "info", "error"]);
    expect(rest.cursor).toBeNull();
    expect(await api.getJobLogs("no-such-job")).toEqual({ logs: [], cursor: null });
  });
});

describe("the log view", () => {
  test("shows each line's level and message, and marks warnings and errors", () => {
    const out = logLines(
      [
        { id: "a", level: "info", message: "started", at: "2026-12-14T10:00:00Z" },
        { id: "b", level: "warn", message: "no cover art", at: "2026-12-14T10:00:01Z" },
        { id: "c", level: "error", message: "timed out", at: "2026-12-14T10:00:02Z" },
      ],
      "3 lines",
    ).outerHTML;
    expect(out).toContain("3 lines");
    expect(out).toContain("INFO</span>started");
    expect(out).toContain('data-mark="warning"');
    expect(out).toContain('data-mark="error"');
    expect(out).toContain("ERROR</span>timed out");
    expect(out).toContain('datetime="2026-12-14T10:00:02Z"');
  });
});

describe("the logs section", () => {
  const lines: JobLog[] = [{ id: "a", level: "info", message: "started", at: "2026-12-14T10:00:00Z" }];
  const settle = () => new Promise((r) => setTimeout(r, 0));
  const mount = (pages: (() => Promise<{ logs: JobLog[]; cursor: string | null }>)[]) => {
    const slot = document.createElement("div");
    document.body.append(slot);
    const api = { getJobLogs: () => pages.shift()!() } as unknown as AdminApi;
    const control = new AbortController();
    jobLogs(slot, api, "j", control.signal);
    return { slot, stop: () => control.abort() };
  };

  test("a failed Load more keeps the lines and says why beside the button", async () => {
    const { slot, stop } = mount([async () => ({ logs: lines, cursor: "a" }), async () => Promise.reject(new Error("The instance didn't answer."))]);
    await settle();
    slot.querySelector<HTMLButtonElement>("[data-keep=job-logs-more]")!.click();
    await settle();
    expect(slot.innerHTML).toContain("INFO</span>started");
    expect(slot.textContent).toContain("The instance didn't answer.");
    expect(slot.textContent).toContain("Load more");
    stop();
  });

  test("loading shows skeleton rows", () => {
    const { slot, stop } = mount([() => new Promise(() => {})]);
    expect(slot.innerHTML).toContain("hv-skeleton");
    expect(slot.textContent).not.toContain("Load more");
    stop();
  });

  test("the last page has no Load more", async () => {
    const { slot, stop } = mount([async () => ({ logs: lines, cursor: null })]);
    await settle();
    expect(slot.innerHTML).toContain("INFO</span>started");
    expect(slot.textContent).not.toContain("Load more");
    stop();
  });

  test("a poll adds only new lines to those drawn, and leaves them be when nothing came", async () => {
    const slot = document.createElement("div");
    document.body.append(slot);
    const more: JobLog = { id: "b", level: "warn", message: "slow", at: "2026-12-14T10:00:01Z" };
    const pages = [{ logs: lines, cursor: null }, { logs: [], cursor: null }, { logs: [more], cursor: null }];
    const api = { getJobLogs: async () => pages.shift()! } as unknown as AdminApi;
    const control = new AbortController();
    const active = jobLogs(slot, api, "j", control.signal);
    await settle();
    active(true);
    const first = slot.querySelector(".hv-code-line")!;
    const figure = slot.querySelector("figure")!;
    document.dispatchEvent(new Event("visibilitychange"));
    await settle();
    expect(slot.querySelector("figure")).toBe(figure);
    document.dispatchEvent(new Event("visibilitychange"));
    await settle();
    expect(slot.querySelector("figure")).toBe(figure);
    expect(slot.querySelector(".hv-code-line")).toBe(first);
    expect(slot.querySelectorAll(".hv-code-line").length).toBe(2);
    expect(slot.querySelector("figcaption")!.textContent).toBe("2 lines");
    control.abort();
  });
});
