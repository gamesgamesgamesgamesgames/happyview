import { describe, expect, test } from "bun:test";
import { toSetting, type PluginSettingDefinition } from "../../data/plugins";
import { draftFromStored, valuesFromDraft } from "./rules";

const definitions: PluginSettingDefinition[] = [
  { key: "index", name: "Index", description: null, type: "string", default: "records" },
  { key: "deleted", name: "Deleted", description: null, type: "bool", default: false },
  { key: "batch", name: "Batch", description: null, type: "number", default: 100, min: 1, max: 1000 },
  { key: "collections", name: "Collections", description: null, type: "list", default: ["a.b.c"] },
  { key: "ranking", name: "Ranking", description: null, type: "enum", options: ["relevance", "recency"], default: "relevance" },
];

describe("a plugin's declared settings", () => {
  test("an untouched form stores nothing, so every setting keeps reading its default", () => {
    const draft = draftFromStored(definitions, {});
    expect(draft).toEqual({ index: "", deleted: false, batch: "", collections: ["a.b.c", ""], ranking: "" });
    expect(valuesFromDraft(definitions, draft)).toEqual({ index: null, deleted: null, batch: null, collections: null, ranking: null });
  });

  test("what the operator set comes back as they set it", () => {
    const stored = { index: "posts", deleted: true, batch: 250, collections: [], ranking: "recency" };
    const draft = draftFromStored(definitions, stored);
    expect(draft).toEqual({ index: "posts", deleted: true, batch: "250", collections: [""], ranking: "recency" });
    expect(valuesFromDraft(definitions, draft)).toEqual(stored);
  });

  test("a number that doesn't parse goes as typed, for HappyView to refuse by name", () => {
    expect(valuesFromDraft(definitions, { ...draftFromStored(definitions, {}), batch: " lots " }).batch).toBe("lots");
    expect(valuesFromDraft(definitions, { ...draftFromStored(definitions, {}), batch: "12.5" }).batch).toBe(12.5);
  });

  test("list rows are trimmed and blank rows dropped", () => {
    expect(valuesFromDraft(definitions, { ...draftFromStored(definitions, {}), collections: [" x.y.z ", "", "a.b.c"] }).collections).toEqual(["x.y.z", "a.b.c"]);
  });

  test("a setting type this dashboard doesn't know is left out", () => {
    expect(toSetting({ key: "k", name: "K", type: "color" })).toBeNull();
    expect(toSetting({ key: "k", name: "K", type: "list", default: ["a", 1] })).toEqual({ key: "k", name: "K", description: null, type: "list", default: ["a"] });
    expect(toSetting({ key: "n", name: "N", type: "number" })).toEqual({ key: "n", name: "N", description: null, type: "number", default: null, min: null, max: null });
  });
});
