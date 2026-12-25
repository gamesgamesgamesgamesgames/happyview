import { describe, expect, test } from "bun:test";
import { AdminApiError } from "./api";
import { createFixtureAdapter, type FixtureMode } from "./fixtures";

const NS = "games.gamesgamesgamesgames";
const api = (mode?: FixtureMode) => createFixtureAdapter({ mode, latencyMs: 0 });

describe("the fixtures adapter", () => {
  test("lists every kind of lexicon, one with a very large record count", async () => {
    const list = await api().listLexicons();
    expect(new Set(list.map((l) => l.type))).toEqual(new Set(["record", "query", "procedure", "definitions"]));
    expect(new Set(list.map((l) => l.source))).toEqual(new Set(["manual", "project", "network", "plugin"]));
    const game = list.find((l) => l.nsid === `${NS}.game`)!;
    expect(game.recordCount).toBeGreaterThan(1_000_000_000);
    expect(game.handlers).toEqual({ set: 4, total: 5 });
  });

  test("a lexicon's detail carries its handler slots and settings", async () => {
    const detail = await api().getLexicon(`${NS}.getGame`);
    expect(detail.handlerSlots).toHaveLength(1);
    expect(detail.handlerSlots[0]!.script?.language).toBe("lua");
    expect(detail.settings.tokenCost).toBe(5);
    expect((detail.json as { defs: { main: { type: string } } }).defs.main.type).toBe("query");
  });

  test("records page by cursor and never repeat", async () => {
    const a = api();
    const first = await a.listRecords(`${NS}.game`, { limit: 25 });
    expect(first.records).toHaveLength(25);
    expect(first.cursor).toBeDefined();
    const second = await a.listRecords(`${NS}.game`, { limit: 25, cursor: first.cursor });
    const uris = new Set([...first.records, ...second.records].map((r) => r.uri));
    expect(uris.size).toBe(50);
  });

  test("the last page has no cursor", async () => {
    const page = await api().listRecords(`${NS}.platform`, { limit: 100, cursor: "200" });
    expect(page.records).toHaveLength(14);
    expect(page.cursor).toBeUndefined();
  });

  test("search finds by DID, handle, URI and rkey", async () => {
    const a = api();
    const [first] = (await a.listRecords(`${NS}.game`, { limit: 1 })).records;
    for (const search of [first!.uri, first!.rkey, `@${first!.handle}`]) {
      const page = await a.listRecords(`${NS}.game`, { search });
      expect(page.records.some((r) => r.uri === first!.uri)).toBe(true);
    }
    expect((await a.listRecords(`${NS}.game`, { search: "did:plc:nobody" })).records).toEqual([]);
  });

  test("a deleted record is gone from lists and from reads", async () => {
    const a = api();
    const [first] = (await a.listRecords(`${NS}.platform`, { limit: 1 })).records;
    await a.deleteRecord(first!.uri);
    const again = await a.listRecords(`${NS}.platform`, { limit: 1 });
    expect(again.records[0]!.uri).not.toBe(first!.uri);
    await expect(a.getRecord(first!.uri)).rejects.toBeInstanceOf(AdminApiError);
  });

  test("an invalid lexicon is refused with issues", async () => {
    const error = await api()
      .saveLexicon({ lexicon: 1, id: "bad", defs: {} })
      .catch((e: unknown) => e);
    expect(error).toBeInstanceOf(AdminApiError);
    expect((error as AdminApiError).kind).toBe("invalid");
    expect((error as AdminApiError).issues.length).toBeGreaterThan(0);
  });

  test("saving a manual lexicon bumps its revision and marks publishing outdated", async () => {
    const a = api();
    const before = await a.getLexicon(`${NS}.game`);
    const result = await a.saveLexicon(before.json);
    expect(result.revision).toBe((before.revision ?? 0) + 1);
    expect((await a.getLexicon(`${NS}.game`)).publication?.status).toBe("outdated");
  });

  test("a deployed project's lexicon saves into its files and is marked edited (HAP-548)", async () => {
    const a = api();
    const detail = await a.getLexicon(`${NS}.getGame`);
    expect(detail.locked).toBe(false);
    await a.saveLexicon({ ...(detail.json as object), description: "Edited here." });
    const after = await a.getLexicon(`${NS}.getGame`);
    expect(after.source).toBe("project");
    expect(after.editedSinceDeploy?.at).toBeDefined();
  });

  test("a project script keeps its source, path and language when saved (HAP-548)", async () => {
    const a = api();
    const id = `xrpc.query:${NS}.getGame`;
    const script = await a.getScript(id);
    expect(script.editedSinceDeploy).toBeNull();
    await expect(a.saveScript({ id, language: "javascript", body: script.body })).rejects.toMatchObject({ kind: "invalid" });
    await a.saveScript({ id, language: script.language, body: script.body + "-- edited\n" });
    const after = await a.getScript(id);
    expect(after.source).toBe("project");
    expect(after.path).toBe(script.path);
    expect(after.editedSinceDeploy?.at).toBeDefined();
  });

  test("auto-publish is rule-wide", async () => {
    const a = api();
    await a.updateLexiconSettings(`${NS}.game`, { autoPublish: false });
    expect((await a.getLexicon(`${NS}.getGame`)).settings.autoPublish).toBe(false);
  });

  test("removing a service unbinds only that one", async () => {
    const a = api();
    await a.removeLexiconFromService(`${NS}.getGame`, "1");
    expect((await a.listLexiconServices(`${NS}.getGame`)).map((s) => s.fragment)).toEqual(["#happyview"]);
  });

  test("each mode puts reads into its state", async () => {
    expect(await api("empty").listLexicons()).toEqual([]);
    await expect(api("error").listLexicons()).rejects.toMatchObject({ kind: "network" });
    await expect(api("forbidden").listScripts()).rejects.toMatchObject({ kind: "forbidden" });
    await expect(api().getLexicon("com.example.missing")).rejects.toMatchObject({ kind: "not-found" });
  });
});
