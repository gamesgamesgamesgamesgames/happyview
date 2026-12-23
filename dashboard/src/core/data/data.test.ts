import { describe, expect, test } from "bun:test";
import { diffLines, diffStats, withContext } from "./diff";
import { handlerLabel, handlerSlots, splitScriptId } from "./handlers";
import { lexiconTitle, nsidAuthority, nsidName, parseAtUri } from "./nsid";
import { isNsid, lineForPath, parseJson, validateLexicon } from "./validate";

describe("NSIDs", () => {
  test("a title is the name segment in title case", () => {
    expect(lexiconTitle("games.example.getGame")).toBe("Get Game");
    expect(lexiconTitle("games.example.game")).toBe("Game");
    expect(lexiconTitle("com.example.ageRating")).toBe("Age Rating");
    expect(lexiconTitle("com.example.getDID")).toBe("Get DID");
  });

  test("the authority is the reversed prefix", () => {
    expect(nsidAuthority("games.gamesgamesgamesgames.game")).toBe("gamesgamesgamesgames.games");
    expect(nsidName("a.b.c")).toBe("c");
  });

  test("AT URIs split into their parts, and anything else doesn't", () => {
    expect(parseAtUri("at://did:plc:abc/com.example.post/3k")).toEqual({ did: "did:plc:abc", collection: "com.example.post", rkey: "3k" });
    expect(parseAtUri("https://example.com")).toBeNull();
  });

  test("NSID validity", () => {
    expect(isNsid("com.example.thing")).toBe(true);
    expect(isNsid("thing")).toBe(false);
    expect(isNsid("com.example.")).toBe(false);
  });
});

describe("handler names (review M4)", () => {
  test("a record has five slots, a query or procedure one called Handler", () => {
    expect(handlerSlots("record").map((s) => s.label)).toEqual(["Any event (fallback)", "Create", "Update", "Delete", "Label applied"]);
    expect(handlerSlots("query").map((s) => s.label)).toEqual(["Handler"]);
    expect(handlerSlots("procedure").map((s) => s.trigger)).toEqual(["xrpc.procedure"]);
    expect(handlerSlots("definitions")).toEqual([]);
  });

  test("labels by trigger, and script ids split at the first colon", () => {
    expect(handlerLabel("xrpc.query")).toBe("Handler");
    expect(handlerLabel("record.delete")).toBe("Delete");
    expect(splitScriptId("record.create:com.example.post")).toEqual({ trigger: "record.create", nsid: "com.example.post" });
  });
});

describe("lexicon validation", () => {
  const good = {
    lexicon: 1,
    id: "com.example.post",
    defs: { main: { type: "record", key: "tid", record: { type: "object", required: ["text"], properties: { text: { type: "string" } } } } },
  };

  test("a valid record lexicon has no issues", () => {
    expect(validateLexicon(good)).toEqual([]);
  });

  test("each problem names its path", () => {
    const bad = {
      lexicon: 2,
      id: "nope",
      defs: { main: { type: "record", key: "uuid", record: { type: "object", required: ["missing"], properties: {} } } },
    };
    expect(validateLexicon(bad).map((i) => i.path)).toEqual(["lexicon", "id", "defs.main.key", "defs.main.record.required[0]"]);
  });

  test("an edit can't rename the lexicon", () => {
    expect(validateLexicon(good, "com.example.other")[0]?.path).toBe("id");
  });

  test("a subscription is a warning, not an error", () => {
    const issues = validateLexicon({ lexicon: 1, id: "com.example.sub", defs: { main: { type: "subscription" } } });
    expect(issues.map((i) => i.severity)).toEqual(["warning"]);
  });

  test("a primary type outside main is an error", () => {
    const issues = validateLexicon({ lexicon: 1, id: "com.example.x", defs: { other: { type: "query" } } });
    expect(issues[0]).toMatchObject({ path: "defs.other.type", severity: "error" });
  });

  test("syntax errors report a line", () => {
    const result = parseJson('{\n  "a": 1,\n  "b": \n}');
    expect(result.ok).toBe(false);
    if (!result.ok) expect(result.line).toBeGreaterThanOrEqual(3);
  });

  test("a path maps to its line in pretty-printed JSON", () => {
    const text = JSON.stringify(good, null, 2);
    const lines = text.split("\n");
    const keyLine = lineForPath(text, "defs.main.key");
    expect(lines[keyLine - 1]).toContain('"key"');
    const requiredLine = lineForPath(text, "defs.main.record.required[0]");
    expect(lines[requiredLine - 1]).toContain('"text"');
    expect(lineForPath(text, "")).toBe(1);
    expect(lineForPath(text, "defs.nothing.here")).toBeGreaterThan(0);
  });
});

describe("the editor diff", () => {
  test("a changed line is one removal and one addition", () => {
    const lines = diffLines("a\nb\nc", "a\nB\nc");
    expect(lines.map((l) => `${l.kind}:${l.text}`)).toEqual(["same:a", "removed:b", "added:B", "same:c"]);
    expect(diffStats(lines)).toEqual({ added: 1, removed: 1 });
  });

  test("context keeps three lines around changes and marks gaps", () => {
    const before = Array.from({ length: 20 }, (_, i) => `line ${i}`).join("\n");
    const after = before.replace("line 10", "line ten");
    const shown = withContext(diffLines(before, after));
    expect(shown.filter((l) => l === null)).toHaveLength(0);
    expect(shown).toHaveLength(8);
    expect(withContext(diffLines("x", "x"))).toEqual([]);
  });

  test("identical text has no changes", () => {
    expect(diffStats(diffLines("a\nb", "a\nb"))).toEqual({ added: 0, removed: 0 });
  });
});
