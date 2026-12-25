import { describe, expect, test } from "bun:test";
import { trail } from "./shell/trail";
import { formatBytes, formatCompact, formatCount, formatMs, formatRelative, formatTimestamp } from "./format";
import { corePaths, resolveCoreRoute } from "./routes";
import { currentCursor, firstPage, nextPage, pageIndex, previousPage } from "./dom/pager";
import { filterLexicons, lexiconTabs, lintText, parseTokenCost, readOnlyReason, settingsPatch } from "./screens/lexicons/rules";
import { eventLabel, filterScripts } from "./screens/scripts/rules";
import { coreNav, currentItem, withGroups } from "./shell/nav";
import type { LexiconDetail, LexiconSummary, ScriptSummary } from "./data/types";

describe("core routes", () => {
  test("sub-pages resolve under their section", () => {
    expect(resolveCoreRoute("/scripts/env")).toEqual({ screen: "scripts", tab: "env" });
    expect(resolveCoreRoute("/scripts/dead-letters")).toEqual({ screen: "scripts", tab: "dead-letters" });
    expect(resolveCoreRoute("/scripts/performance")).toEqual({ screen: "scripts", tab: "performance" });
    expect(resolveCoreRoute("/api")).toEqual({ screen: "redirect", to: "/api/clients" });
    expect(resolveCoreRoute("/api/keys")).toEqual({ screen: "api", tab: "keys" });
    // The JSON is a tab now, at the editor's old address (Trezy, Dec 2).
    expect(resolveCoreRoute(corePaths.editor("com.example.post"))).toEqual({ screen: "lexicon", nsid: "com.example.post", tab: "json" });
  });

  test("every screen resolves, and paths round-trip", () => {
    expect(resolveCoreRoute("/lexicons")).toEqual({ screen: "lexicons" });
    expect(resolveCoreRoute("/lexicons/new")).toEqual({ screen: "new-lexicon" });
    expect(resolveCoreRoute(corePaths.lexicon("com.example.post"))).toEqual({ screen: "lexicon", nsid: "com.example.post", tab: "details" });
    expect(resolveCoreRoute(corePaths.lexicon("com.example.post", "records"))).toEqual({
      screen: "lexicon",
      nsid: "com.example.post",
      tab: "records",
    });
    expect(resolveCoreRoute(corePaths.record("com.example.post", "did:plc:abc", "3k"))).toEqual({
      screen: "record",
      nsid: "com.example.post",
      did: "did:plc:abc",
      rkey: "3k",
    });
    expect(resolveCoreRoute(corePaths.script("record.create:com.example.post"))).toEqual({
      screen: "script",
      id: "record.create:com.example.post",
    });
  });

  test("the root and the default tab have one address each", () => {
    expect(resolveCoreRoute("/")).toEqual({ screen: "overview" });
    expect(resolveCoreRoute("/lexicons/com.example.post/details")).toEqual({ screen: "redirect", to: "/lexicons/com.example.post" });
  });

  test("unknown and malformed paths are not found", () => {
    expect(resolveCoreRoute("/lexicons/com.example.post/nope")).toEqual({ screen: "not-found" });
    expect(resolveCoreRoute("/lexicons/%E0%A4%A")).toEqual({ screen: "not-found" });
    expect(resolveCoreRoute("/elsewhere")).toEqual({ screen: "not-found" });
  });

  test("the breadcrumb names lexicons by full NSID", () => {
    const crumbs = trail({ screen: "lexicon", nsid: "com.example.post", tab: "details" }, "/v3");
    expect(crumbs).toHaveLength(2);
    expect(crumbs[0]).toEqual({ label: "Lexicons", to: "/v3/lexicons" });
    expect(crumbs[1]).toEqual({ label: "com.example.post", mono: true });
  });
});

describe("formatting", () => {
  test("one timestamp format", () => {
    expect(formatTimestamp("2026-11-18T14:16:00Z", "UTC")).toBe("18 Nov 2026, 14:16");
    expect(formatTimestamp("2026-01-05T03:04:00Z", "UTC")).toBe("5 Jan 2026, 03:04");
  });

  test("relative time", () => {
    const now = Date.parse("2026-11-27T12:00:00Z");
    expect(formatRelative("2026-11-27T11:59:40Z", now)).toBe("just now");
    expect(formatRelative("2026-11-27T09:00:00Z", now)).toBe("3 hours ago");
    expect(formatRelative("2026-11-25T12:00:00Z", now)).toBe("2 days ago");
  });

  test("numbers", () => {
    expect(formatCount(1292879745)).toBe("1,292,879,745");
    expect(formatCompact(1292879745)).toBe("1.29B");
    expect(formatCompact(214)).toBe("214");
    expect(formatBytes(1.6 * 1024 * 1024)).toBe("1.6 MiB");
    expect(formatMs(2.2)).toBe("2.2 ms");
    expect(formatMs(0.5)).toBe("0.50 ms");
  });
});

describe("the sidebar", () => {
  test("groups follow review M6, and host groups append", () => {
    const groups = withGroups(coreNav("/v3"), [{ id: "project", label: "Project", items: [] }]);
    expect(groups.map((g) => g.label)).toEqual(["Overview", "Data", "Integrations", "Metrics", "Settings", "Project"]);
    expect(withGroups(coreNav("/v3"), [{ id: "x", label: "X", items: [] }], "data").map((g) => g.id)[2]).toBe("x");
  });

  test("a lexicon's pages keep Lexicons current", () => {
    expect(currentItem(coreNav("/v3"), "/v3/lexicons/com.example.post/records")).toBe("/v3/lexicons");
    expect(currentItem(coreNav("/v3"), "/v3/scripts")).toBe("/v3/scripts");
    expect(currentItem(coreNav("/v3"), "/v3/lexiconsish")).toBeUndefined();
  });
});

const summary = (nsid: string, type: LexiconSummary["type"], description?: string): LexiconSummary => ({
  nsid,
  type,
  source: "manual",
  description,
  authority: { domain: "example.com", did: null },
  handlers: { set: 0, total: 0 },
});

describe("screen logic", () => {
  test("lexicons filter by type and text, sorted by NSID", () => {
    const list = [summary("com.b.post", "record"), summary("com.a.get", "query", "Fetch a thing"), summary("com.a.post", "record")];
    expect(filterLexicons(list, { query: "", type: "record" }).map((l) => l.nsid)).toEqual(["com.a.post", "com.b.post"]);
    expect(filterLexicons(list, { query: "fetch", type: "all" }).map((l) => l.nsid)).toEqual(["com.a.get"]);
  });

  test("scripts filter by id, description or language", () => {
    const script = (id: string, language: string): ScriptSummary => ({
      id,
      trigger: id.split(":")[0]!,
      nsid: id.split(":")[1]!,
      language,
      source: "manual",
      runnable: true,
    });
    const list = [script("xrpc.query:com.b.get", "typescript"), script("record.create:com.a.post", "lua")];
    expect(filterScripts(list, "").map((s) => s.nsid)).toEqual(["com.a.post", "com.b.get"]);
    expect(filterScripts(list, "typescript")).toHaveLength(1);
    const deleted = { ...script("account:delete", "lua"), trigger: "account", nsid: "delete" };
    expect(filterScripts([...list, deleted], "account deleted").map((s) => s.id)).toEqual(["account:delete"]);
  });

  test("a repo event's row reads its name, not its trigger (Trezy, Dec 21)", () => {
    expect(eventLabel("account:delete")).toBe("Account deleted");
    expect(eventLabel("xrpc.query:com.b.get")).toBeUndefined();
    expect(eventLabel("job.run:export")).toBeUndefined();
  });

  test("tabs follow the architecture: JSON, Scripts, Records, Publishing, Settings", () => {
    expect(lexiconTabs({ type: "record", source: "manual" })).toEqual(["details", "json", "scripts", "records", "publishing", "settings"]);
    expect(lexiconTabs({ type: "query", source: "project" })).toEqual(["details", "json", "scripts", "publishing", "settings"]);
    expect(lexiconTabs({ type: "definitions", source: "manual" })).toEqual(["details", "json", "publishing"]);
    expect(lexiconTabs({ type: "record", source: "network" })).toEqual(["details", "json", "scripts", "records", "settings"]);
  });

  test("network and project lexicons are read-only, and say why", () => {
    expect(readOnlyReason({ source: "network" })).toContain("From the network");
    expect(readOnlyReason({ source: "project", path: "src/x.json" })).toContain("src/x.json");
    expect(readOnlyReason({ source: "manual" })).toBeUndefined();
  });

  test("record paging walks forward and back by cursor", () => {
    let paging = firstPage();
    expect(currentCursor(paging)).toBeUndefined();
    paging = nextPage(nextPage(paging, "25"), "50");
    expect(pageIndex(paging)).toBe(2);
    expect(currentCursor(paging)).toBe("50");
    paging = previousPage(paging);
    expect(currentCursor(paging)).toBe("25");
    expect(previousPage(firstPage())).toEqual(firstPage());
  });

  test("token cost parses, with empty meaning the default", () => {
    expect(parseTokenCost("")).toEqual({ ok: true, value: null });
    expect(parseTokenCost(" 5 ")).toEqual({ ok: true, value: 5 });
    expect(parseTokenCost("0")).toEqual({ ok: true, value: 0 });
    expect(parseTokenCost("-1").ok).toBe(false);
    expect(parseTokenCost("2.5").ok).toBe(false);
    expect(parseTokenCost("1000001")).toEqual({ ok: true, value: 1_000_001 });
    expect(parseTokenCost("2147483648").ok).toBe(false);
  });

  test("settings save only what changed", () => {
    const lexicon = {
      ...summary("com.a.get", "query"),
      json: {},
      handlerSlots: [],
      settings: { tokenCost: 5, defaultTokenCost: 3, autoPublish: true },
    } as LexiconDetail;
    expect(settingsPatch(lexicon, { tokenCost: "5", autoPublish: true })).toEqual({});
    expect(settingsPatch(lexicon, { tokenCost: "", autoPublish: false })).toEqual({ tokenCost: null, autoPublish: false });
    expect(settingsPatch(lexicon, { tokenCost: "x", autoPublish: true })).toEqual({ error: "Use a whole number, 0 or more." });
  });

  test("the editor pins syntax and lexicon problems to lines", () => {
    const syntax = lintText('{\n  "lexicon": 1,\n  "id": \n}');
    expect(syntax).toHaveLength(1);
    expect(syntax[0]!.line).toBe(4);
    const doc = JSON.stringify({ lexicon: 1, id: "com.example.post", defs: { main: { type: "record", key: "uuid", record: { type: "object" } } } }, null, 2);
    const issues = lintText(doc, "com.example.post");
    expect(issues).toHaveLength(1);
    expect(doc.split("\n")[issues[0]!.line - 1]).toContain('"key"');
  });
});

describe("sheets over lists (review, Dec 2)", () => {
  test("a card's foot and head layers make no stacking context, so a menu in them rises over the next card", async () => {
    const css = await Bun.file(new URL("./core.css", import.meta.url)).text();
    const rule = (selector: string) => css.slice(css.indexOf(`${selector} {`), css.indexOf("}", css.indexOf(`${selector} {`)));
    expect(rule(".hv-row-foot")).not.toContain("z-index");
    const layers = css.slice(css.indexOf(".hv-row-head > .hv-inline,"), css.indexOf("}", css.indexOf(".hv-row-head > .hv-inline,")));
    expect(layers).not.toContain("z-index");
  });
});

test("the old dashboard's addresses go to where their pages are now", () => {
  const to = (path: string) => {
    const route = resolveCoreRoute(path);
    return route.screen === "redirect" ? route.to : route.screen;
  };
  expect(to("/settings")).toBe("/general");
  expect(to("/settings/linked-repos")).toBe("/linked-repos");
  expect(to("/settings/env-variables")).toBe("/scripts/env");
  expect(to("/settings/experiments")).toBe("/general/feature-flags");
  expect(to("/settings/oauth-keys")).toBe("/service-identity/oauth-keys");
  expect(to("/settings/plugins/add/did:plc:abc/search")).toBe("/plugins/add/did%3Aplc%3Aabc/search");
  expect(to("/settings/scripts/record.index:com.example.post")).toBe("/scripts/record.index%3Acom.example.post");
  expect(to("/users")).toBe("/team");
  expect(to("/backfill")).toBe("/jobs");
  expect(to("/settings/general/extra")).toBe("not-found");
  expect(to("/settings/nothing")).toBe("not-found");
});
