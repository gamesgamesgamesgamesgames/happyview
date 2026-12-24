import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter } from "../../data/happyview";
import { h } from "../../dom/h";
import { withDom } from "../../testing/dom";
import { envVarRow } from "./envPanel";

withDom();

const row = (variable: Parameters<typeof envVarRow>[0]) =>
  envVarRow(
    variable,
    h("template"),
    () => {},
    () => {},
  ).outerHTML;

describe("script variables", () => {
  test("the adapter reads unreadable", async () => {
    const api = createHappyViewAdapter({
      send: async () =>
        new Response(
          JSON.stringify([
            { key: "A", unreadable: false, created_at: "2026-12-01T00:00:00Z", updated_at: "2026-12-02T00:00:00Z" },
            { key: "B", unreadable: true, created_at: "2026-12-01T00:00:00Z", updated_at: "2026-12-01T00:00:00Z" },
            "C",
          ]),
          { status: 200 },
        ),
    });
    const vars = await api.listScriptVariables();
    expect(vars.map(({ key, unreadable }) => ({ key, unreadable }))).toEqual([
      { key: "A", unreadable: false },
      { key: "B", unreadable: true },
      { key: "C", unreadable: false },
    ]);
  });

  test("a readable variable shows no warning", () => {
    const out = row({ key: "MEILISEARCH_KEY", unreadable: false });
    expect(out).toContain("encrypted");
    expect(out).not.toContain("can't be read");
    expect(out).not.toContain("Set again");
    expect(out).toContain(`aria-label="Replace MEILISEARCH_KEY's value"`);
  });

  test("an unreadable variable says so and offers to set it again", () => {
    const out = row({ key: "IGDB_SECRET", unreadable: true });
    expect(out).toContain("hv-badge--danger");
    expect(out).toContain("can't be read with this instance's key");
    expect(out).toContain('aria-label="Set IGDB_SECRET again"');
  });

  test("setting an unreadable variable again makes it readable (fixtures)", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    expect((await api.listScriptVariables()).find((v) => v.key === "IGDB_SECRET")?.unreadable).toBe(true);
    await api.setScriptVariable("IGDB_SECRET", "new");
    expect((await api.listScriptVariables()).find((v) => v.key === "IGDB_SECRET")?.unreadable).toBe(false);
  });
});
