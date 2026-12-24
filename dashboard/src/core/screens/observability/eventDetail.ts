import type { LogEvent } from "../../data/types";
import { badge } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { fact, h, type Child } from "../../dom/h";
import { formatBytes, formatMs } from "../../format";

/** Detail keys laid out on their own; the rest show as JSON under "other". */
const KNOWN = ["error", "errorType", "method", "line", "input", "params", "response", "script_source", "caller_did", "duration_ms", "response_size", "message", "level"];
const ACCESS_KEYS = ["grant_id", "reason", "uris"];

export const isSpaceAccess = (type: string) => type === "space.access_granted" || type === "space.access_revoked" || type === "space.moderator_read";

/** The grant a `space.access_granted` event made, whose reads can be listed. */
export function grantOf(event: LogEvent): string | undefined {
  const id = (event.detail as Record<string, unknown> | null)?.grant_id;
  return event.type === "space.access_granted" && typeof id === "string" ? id : undefined;
}

const text = (value: unknown) => (typeof value === "string" ? value : JSON.stringify(value));
const section = (title: string, ...children: Child[]) => h("section", { class: "hv-stack" }, h("h3", { class: "hv-section-title" }, title), ...children);

/** What the keys left after the known ones hold, or null when nothing is left. */
export function otherDetail(event: LogEvent): Record<string, unknown> | null {
  const detail = event.detail;
  if (!detail || typeof detail !== "object" || Array.isArray(detail)) return detail === null || detail === undefined ? null : { value: detail };
  const shown = isSpaceAccess(event.type) ? [...KNOWN, ...ACCESS_KEYS] : KNOWN;
  const rest = Object.entries(detail).filter(([key]) => !shown.includes(key));
  return rest.length > 0 ? Object.fromEntries(rest) : null;
}

/**
 * An event's detail laid out: the call's facts, a plugin's message, the
 * error with its type and line, the request and response, the script
 * source with the failing line marked, a grant's reason and what it read,
 * and whatever else it carries as JSON.
 */
export function eventDetail(event: LogEvent, { name, reads }: { name: (did: string) => Child; reads?: Child }): HTMLElement {
  const d = (event.detail && typeof event.detail === "object" && !Array.isArray(event.detail) ? event.detail : {}) as Record<string, unknown>;
  const access = isSpaceAccess(event.type);
  const line = typeof d.line === "number" ? d.line : undefined;
  const other = otherDetail(event);
  const facts = [
    d.method != null && fact("method", h("span", { class: "hv-mono hv-break" }, text(d.method))),
    typeof d.caller_did === "string" && fact("caller", name(d.caller_did)),
    typeof d.duration_ms === "number" && fact("duration", h("span", { class: "hv-num" }, formatMs(d.duration_ms))),
    typeof d.response_size === "number" && fact("response size", h("span", { class: "hv-num" }, formatBytes(d.response_size))),
    access && typeof d.grant_id === "string" && fact("grant", h("span", { class: "hv-mono hv-break" }, d.grant_id)),
    event.type === "space.access_granted" && d.reason != null && fact("reason", text(d.reason), true),
  ].filter(Boolean);
  return h(
    "div",
    { class: "hv-stack" },
    facts.length > 0 && h("dl", { class: "hv-facts" }, facts),
    d.message != null &&
      section("message", d.level != null && h("span", null, badge(text(d.level))), h("p", { class: "hv-prewrap hv-mono hv-break" }, text(d.message))),
    d.error != null &&
      section(
        "error",
        (d.errorType != null || line !== undefined) && h("span", { class: "hv-inline" }, d.errorType != null && badge(text(d.errorType), "danger"), line !== undefined && badge(`line ${line}`)),
        h("p", { class: "hv-prewrap hv-danger-text hv-break" }, text(d.error)),
      ),
    (d.input != null || d.params != null) && codeView(JSON.stringify(d.input ?? d.params, null, 2), d.input != null ? "Request input" : "Request params"),
    d.response != null && codeView(JSON.stringify(d.response, null, 2), "Response"),
    typeof d.script_source === "string" && codeView(d.script_source, "Script source", { language: "lua", marks: line !== undefined ? new Map([[line, "error" as const]]) : undefined }),
    event.type === "space.moderator_read" &&
      Array.isArray(d.uris) &&
      d.uris.length > 0 &&
      section("records read", h("ul", { class: "hv-plain-list hv-mono hv-break" }, d.uris.map((uri) => h("li", null, text(uri))))),
    reads,
    other && codeView(JSON.stringify(other, null, 2), "Other detail"),
  );
}
