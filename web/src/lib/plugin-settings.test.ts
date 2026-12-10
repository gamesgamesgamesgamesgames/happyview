import { describe, expect, it } from "vitest";

import type { PluginSettingDefinition } from "./api";
import { draftFromStored, valuesFromDraft } from "./plugin-settings";

const definitions: PluginSettingDefinition[] = [
  { key: "label", name: "Label", type: "string", default: "x" },
  { key: "strict", name: "Strict", type: "bool", default: true },
  { key: "limit", name: "Limit", type: "number", min: 0 },
  { key: "hosts", name: "Hosts", type: "list" },
  { key: "mode", name: "Mode", type: "enum", options: ["allow", "block"] },
];

describe("plugin settings form", () => {
  it("leaves unset settings empty, so they read their default", () => {
    const draft = draftFromStored(definitions, {});
    expect(draft).toEqual({
      label: "",
      strict: true,
      limit: "",
      hosts: [""],
      mode: "",
    });
    expect(valuesFromDraft(definitions, draft)).toEqual({
      label: null,
      strict: null,
      limit: null,
      hosts: null,
      mode: null,
    });
  });

  it("round-trips stored values", () => {
    const stored = {
      label: "groups",
      strict: false,
      limit: 5,
      hosts: ["a.example", "b.example"],
      mode: "block",
    };
    const draft = draftFromStored(definitions, stored);
    expect(draft.hosts).toEqual(["a.example", "b.example", ""]);
    expect(valuesFromDraft(definitions, draft)).toEqual(stored);
  });

  it("sends an unparseable number as typed, for the server to refuse", () => {
    const draft = draftFromStored(definitions, {});
    draft.limit = "ten";
    expect(valuesFromDraft(definitions, draft).limit).toBe("ten");
  });
});
