import { h, redraw, skeleton } from "../../dom/h";
import { resource } from "../../dom/resource";
import { formatCount } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { pipelineLead, pipelineProblems, type PipelineFacts } from "./problems";

/**
 * Observability › Pipeline: what's wrong now, over the last 24 hours. Dead
 * letters, then collections whose records failed, timed out, or were
 * dead-lettered, then scripts that failed, each a link to where it's fixed.
 * A healthy instance is one line, not a wall of zeros. A part that couldn't
 * be read is left out, and then "Nothing failing" isn't said.
 */
export function pipelinePanel(panel: HTMLElement, { api, basePath }: CoreInstance, signal: AbortSignal): void {
  const ingest = resource(() => api.listIngestMetrics("24h"), () => draw(), signal);
  const scripts = resource(() => api.listScriptMetrics("24h").catch(() => null), () => draw(), signal);
  const deadLetters = resource(
    () => api.listDeadLetters({ status: "unresolved", limit: 100 }).then((p) => ({ count: p.deadLetters.length, more: Boolean(p.cursor) })).catch(() => null),
    () => draw(),
    signal,
  );
  const running = resource(
    () => api.listJobs({ status: "running", limit: 100 }).then((p) => ({ count: p.jobs.length, more: Boolean(p.cursor) })).catch(() => null),
    () => draw(),
    signal,
  );
  const link = (to: string, mono: boolean, text: string) => h("a", { class: mono ? "hv-row-link hv-mono" : "hv-row-link", href: `${basePath}${to}` }, text);

  function draw(): void {
    if ([ingest, scripts, deadLetters, running].some((r) => r.get().status === "loading")) return redraw(panel, skeleton("Checking the pipeline…", 3));
    const i = ingest.get();
    const s = scripts.get();
    const d = deadLetters.get();
    const r = running.get();
    const facts: PipelineFacts = {
      ingest: i.status === "ready" && i.data.enabled ? i.data.rows : null,
      scripts: s.status === "ready" && s.data?.enabled ? s.data.scripts : null,
      metricsOff: (i.status === "ready" && !i.data.enabled) || (s.status === "ready" && s.data !== null && !s.data.enabled),
      unread: i.status === "error" || (s.status === "ready" && s.data === null),
      deadLetters: d.status === "ready" ? d.data : null,
      running: r.status === "ready" ? r.data : null,
    };
    const problems = pipelineProblems(facts);
    const lead = pipelineLead(facts, problems);
    const jobs = facts.running;
    redraw(
      panel,
      h(
        "div",
        { class: "hv-stack" },
        h(
          "section",
          { class: "hv-section", "aria-labelledby": "pipeline-heading" },
          h("h2", { id: "pipeline-heading", class: "hv-section-title" }, "failing"),
          // With script metrics off, ingest and script failures can't be seen: never "Nothing failing" then.
          lead.metricsNote &&
            h("p", { class: "hv-notice", role: "note" }, "Script metrics are off on this instance, so failed records and script runs can't be shown here. Turn them on in General."),
          facts.unread &&
            !facts.metricsOff &&
            h(
              "p",
              { class: "hv-notice", role: "note" },
              "Couldn't read failed records or script runs just now, so they aren't listed. ",
              h("button", { type: "button", class: "hv-link-button", "data-keep": "pipeline-retry", onclick: () => (ingest.reload(), scripts.reload()) }, "Try again"),
            ),
          problems.length === 0
            ? lead.ok && h("p", { class: "hv-pipeline-ok" }, "Nothing failing.")
            : h(
                "ul",
                { class: "hv-rows", "aria-label": "Problems, worst first" },
                problems.map((p) =>
                  h(
                    "li",
                    null,
                    h(
                      "article",
                      { class: "hv-row" },
                      h(
                        "div",
                        { class: "hv-row-main" },
                        h(
                          "div",
                          { class: "hv-row-head" },
                          h(
                            "h3",
                            { class: "hv-row-title" },
                            p.kind === "ingest" && p.nsid
                              ? link(corePaths.lexicon(p.nsid), true, p.title)
                              : p.kind === "dead-letters"
                                ? link(corePaths.scriptsTab("dead-letters"), false, p.title)
                                : link(corePaths.scriptsTab("performance"), true, p.title),
                          ),
                        ),
                        h("p", { class: "hv-sub" }, p.detail),
                      ),
                    ),
                  ),
                ),
              ),
          jobs && h("p", { class: "hv-sub" }, `${jobs.count === 0 ? "No" : `${formatCount(jobs.count)}${jobs.more ? "+" : ""}`} ${jobs.count === 1 && !jobs.more ? "job" : "jobs"} running.`),
        ),
      ),
    );
  }
  draw();
}
