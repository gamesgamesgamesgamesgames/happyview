import { describe, expect, test } from "bun:test";
import { lexiconQueryString } from "../../data/api";
import { createFixtureAdapter } from "../../data/fixtures";
import { lexiconQuery } from "./rules";

const state = (sort: string, descending: boolean, filters: Record<string, { choice?: string }> = {}) => ({ sort, descending, filters });

describe("lexicon list params (HAP-623)", () => {
  test("search, type, network and sort go to the instance", () => {
    expect(lexiconQuery("  game ", state("updated", true, { type: { choice: "record" }, source: { choice: "network" } }))).toEqual({
      q: "game",
      type: "record",
      layer: "network",
      sort: "updated_at",
      dir: "desc",
    });
  });

  test("what the instance can't take stays here", () => {
    // "Added here" is two layers; "subscription" isn't a type it filters on; scripts isn't a sort it has.
    expect(lexiconQuery("", state("handlers", false, { type: { choice: "subscription" }, source: { choice: "here" } }))).toEqual({
      q: undefined,
      type: undefined,
      layer: undefined,
      sort: "id",
      dir: "asc",
    });
  });

  test("the query string carries only what's set", () => {
    expect(lexiconQueryString({}, false)).toBe("");
    expect(lexiconQueryString({ q: "a b", sort: "id", dir: "asc", limit: 500 }, true)).toBe("?q=a+b&sort=id&dir=asc&counts=true&limit=500");
    expect(lexiconQueryString({ cursor: "abc", q: "  " }, false)).toBe("?cursor=abc");
  });

  test("the fixtures page like the instance: a cursor only while more are left", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const all = await api.listLexiconPage({});
    expect(all.cursor).toBeNull();
    const one = await api.listLexiconPage({ limit: 1, sort: "id" });
    expect(one.lexicons).toHaveLength(1);
    expect(one.cursor).not.toBeNull();
    const rest = await api.listLexiconPage({ limit: 500, sort: "id", cursor: one.cursor! });
    expect([...one.lexicons, ...rest.lexicons].map((l) => l.nsid)).toEqual(all.lexicons.map((l) => l.nsid).sort());
    expect(rest.cursor).toBeNull();
  });
});

describe("the JSON draft (review, Dec 3)", () => {
  test("the same document in another key order or spacing isn't a change", async () => {
    const { sameJson } = await import("./rules");
    expect(sameJson('{"lexicon":1,"id":"a.b.c","defs":{"main":{"type":"query"}}}', '{\n  "defs": { "main": { "type": "query" } },\n  "id": "a.b.c",\n  "lexicon": 1\n}')).toBe(true);
    expect(sameJson('{"id":"a.b.c"}', '{"id":"a.b.d"}')).toBe(false);
    expect(sameJson("{", "{}")).toBe(false);
  });
});

test("the page's JSON check includes the id: a renamed lexicon is a problem, not a new one (review, Dec 3)", async () => {
  const { lintText } = await import("./rules");
  const renamed = JSON.stringify({ lexicon: 1, id: "a.b.renamed", defs: { main: { type: "query" } } }, null, 2);
  expect(lintText(renamed, "a.b.original").some((i) => i.severity === "error")).toBe(true);
  expect(lintText(renamed.replace("a.b.renamed", "a.b.original"), "a.b.original").some((i) => i.severity === "error")).toBe(false);
});

test("after a save, only the saved text gives way to the reload; an edit typed meanwhile stays (review, Dec 3)", async () => {
  const { afterReload } = await import("./rules");
  const reloaded = '{"defs":{},"id":"a.b.c","lexicon":1}';
  expect(afterReload('{"lexicon":1,"id":"a.b.c","defs":{}}', '{"lexicon":1,"id":"a.b.c","defs":{}}', reloaded)).toBeNull();
  expect(afterReload('{"lexicon":1,"id":"a.b.c","defs":{"x":1}}', '{"lexicon":1,"id":"a.b.c","defs":{}}', reloaded)).toBe('{"lexicon":1,"id":"a.b.c","defs":{"x":1}}');
  expect(afterReload('{"id":"a.b.c","lexicon":1,"defs":{}}', null, reloaded)).toBeNull();
  expect(afterReload(null, null, reloaded)).toBeNull();
});
