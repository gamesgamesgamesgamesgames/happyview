import { describe, expect, test } from "bun:test";
import { AdminApiError } from "../../data/api";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import { saveBar, type SaveState } from "../../dom/saveBar";
import { corePaths, resolveCoreRoute } from "../../routes";
import { withDom } from "../../testing/dom";
import { jsonDraft } from "./lexiconEditor";
import { lookupError } from "./rules";

withDom();

describe("Add lexicon", () => {
  test("writing one and following one from the network are each their own page", () => {
    expect(resolveCoreRoute(corePaths.newLexicon())).toEqual({ screen: "new-lexicon" });
    expect(resolveCoreRoute(corePaths.newNetworkLexicon())).toEqual({ screen: "new-network-lexicon" });
    expect(resolveCoreRoute("/lexicons/new/other")).toEqual({ screen: "not-found" });
  });
});

describe("a network lexicon on fixtures", () => {
  test("resolves, adds as a network lexicon with its backfill, and then exists", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const resolved = await api.resolveNetworkLexicon("app.bsky.feed.post");
    expect(resolved).toMatchObject({ type: "record", exists: false, authorityDid: expect.stringMatching(/^did:/) });
    const added = await api.addNetworkLexicon("app.bsky.feed.post", { indexed: true });
    expect(added.backfillJobId).not.toBeNull();
    const detail = await api.getLexicon("app.bsky.feed.post");
    expect(detail.source).toBe("network");
    expect(detail.settings.indexed).toBe(true);
    expect((await api.resolveNetworkLexicon("app.bsky.feed.post")).exists).toBe(true);
  });

  test("not indexed, nothing backfills; a query has no indexing", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    expect((await api.addNetworkLexicon("app.bsky.feed.post", { indexed: false })).backfillJobId).toBeNull();
    expect((await api.getLexicon("app.bsky.feed.post")).settings.indexed).toBe(false);
    expect((await api.resolveNetworkLexicon("app.bsky.feed.getTimeline")).type).toBe("query");
  });

  test("an NSID nobody publishes is not found, and says so", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const cause = await api.resolveNetworkLexicon("com.example.nothing").catch((e: unknown) => e);
    expect(cause).toBeInstanceOf(AdminApiError);
    expect((cause as AdminApiError).kind).toBe("not-found");
    expect(lookupError("com.example.nothing", cause)).toContain("No lexicon found for com.example.nothing");
  });

  test("a replaced lookup is dropped", async () => {
    const api = createFixtureAdapter({ latencyMs: 5 });
    const controller = new AbortController();
    const pending = api.resolveNetworkLexicon("app.bsky.feed.post", controller.signal);
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  });
});

describe("a network lexicon on HappyView", () => {
  test("resolves on its preview route and adds with a backfill only when indexed", async () => {
    const calls: { method: string; path: string; json?: unknown }[] = [];
    const send = async ({ method, path, json }: AdminRequest) => {
      calls.push({ method, path, json });
      if (path === "/admin/network-lexicons/resolve/app.bsky.feed.post")
        return Response.json({ nsid: "app.bsky.feed.post", authority_did: "did:plc:bsky", type: "record", lexicon_json: { id: "app.bsky.feed.post" } });
      if (path === "/admin/network-lexicons" && method === "POST")
        return Response.json({ nsid: "app.bsky.feed.post", authority_did: "did:plc:bsky", revision: 1, backfill_job_id: null }, { status: 201 });
      return Response.json({ error: "not found" }, { status: 404 });
    };
    const api = createHappyViewAdapter({ send });
    expect(await api.resolveNetworkLexicon("app.bsky.feed.post")).toEqual({
      nsid: "app.bsky.feed.post",
      authorityDid: "did:plc:bsky",
      type: "record",
      json: { id: "app.bsky.feed.post" },
      exists: false,
    });
    await api.addNetworkLexicon("app.bsky.feed.post", { indexed: true });
    await api.addNetworkLexicon("app.bsky.feed.post", { indexed: false });
    await api.addNetworkLexicon("app.bsky.feed.post", {});
    const posts = calls.filter((c) => c.method === "POST").map((c) => c.json);
    expect(posts).toEqual([
      { nsid: "app.bsky.feed.post", indexed: true, backfill: true },
      { nsid: "app.bsky.feed.post", indexed: false, backfill: false },
      { nsid: "app.bsky.feed.post", backfill: false },
    ]);
    // Never the upload route: that would make it an uploaded lexicon.
    expect(calls.some((c) => c.path === "/admin/lexicons" && c.method === "POST")).toBe(false);
  });
});

describe("a new lexicon's save bar", () => {
  const mount = () => {
    const host = document.createElement("div");
    document.body.replaceChildren(host);
    const update = saveBar(host, { label: "Save the lexicon JSON", dialog: document.createElement("dialog"), quiet: true, onDiscard: () => {}, onSave: () => {}, onReview: () => {} }, new AbortController().signal);
    const shown = () => [...host.querySelectorAll<HTMLButtonElement>(".hv-save-bar button")].filter((b) => !b.hidden && !b.closest("[hidden]")).map((b) => b.textContent);
    return { host, shown, set: (state: Partial<SaveState>) => update({ dirty: false, saving: false, saved: false, ...state }) };
  };

  test("shows Save before anything changes, without Discard or a review", () => {
    const { host, shown, set } = mount();
    set({ isNew: true, review: { reviewing: false } });
    expect(host.querySelector(".hv-save-bar-status")!.textContent).toBe("Not saved yet");
    expect(shown()).toEqual(["Save"]);
  });

  test("once it exists, an untouched one has no bar", () => {
    const { host, set } = mount();
    set({ review: { reviewing: false } });
    expect(host.querySelector<HTMLElement>(".hv-save-bar")!.hidden).toBe(true);
  });

  test("a changed new one has the whole bar, and the review reads Continue editing while it shows", () => {
    const { host, shown, set } = mount();
    set({ dirty: true, isNew: true, review: { reviewing: false } });
    expect(shown()).toEqual(["Discard", "Review changes", "Save"]);
    expect(host.querySelector(".hv-save-bar-status")!.textContent).toBe("Unsaved changes");
    set({ dirty: true, isNew: true, review: { reviewing: true } });
    expect(shown()).toEqual(["Discard", "Continue editing", "Save"]);
  });
});

describe("a lexicon's JSON draft (review, Dec 3)", () => {
  const saved = JSON.stringify({ lexicon: 1, id: "a.b.c", defs: { main: { type: "query" } } }, null, 2);

  test("another key order isn't a change; a new lexicon's draft counts any edit", () => {
    const draft = jsonDraft(saved, { expectedId: "a.b.c" });
    draft.setText(JSON.stringify({ id: "a.b.c", defs: { main: { type: "query" } }, lexicon: 1 }));
    expect(draft.dirty()).toBe(false);
    const fresh = jsonDraft(saved, { exact: true });
    fresh.setText(`${saved} `);
    expect(fresh.dirty()).toBe(true);
  });

  test("a renamed lexicon is a problem, not a new one", () => {
    const draft = jsonDraft(saved, { expectedId: "a.b.c" });
    draft.setText(saved.replace("a.b.c", "a.b.d"));
    expect(draft.problems()).toBeGreaterThan(0);
  });

  test("what was saved isn't a change while the reload comes, and gives way to it", async () => {
    const draft = jsonDraft(saved, { expectedId: "a.b.c" });
    const edited = saved.replace('"query"', '"procedure"');
    draft.setText(edited);
    await draft.save(false, async () => {
      draft.stored(edited);
      return { issues: [] };
    });
    expect(draft.dirty()).toBe(false);
    draft.reloaded(JSON.stringify(JSON.parse(edited), null, 2));
    expect(draft.text()).toBe(JSON.stringify(JSON.parse(edited), null, 2));
    expect(draft.dirty()).toBe(false);
  });

  test("saved with the settings, how it went is the bar's to say", async () => {
    const draft = jsonDraft(saved, { expectedId: "a.b.c" });
    draft.setText(saved.replace('"query"', '"procedure"'));
    await draft.save(false, async () => ({ issues: [{ path: "defs", message: "odd", severity: "warning" }] }), true);
    expect(draft.note()).toBe("Saved, with 1 warning.");
  });

  test("the instance's refusal lands on lines, and the next edit clears it", async () => {
    const draft = jsonDraft(saved, { expectedId: "a.b.c" });
    draft.setText(saved.replace('"query"', '"procedure"'));
    await draft.save(false, async () => {
      throw new AdminApiError("invalid", "Refused", { issues: [{ path: "defs.main", message: "No.", severity: "error" }] });
    });
    expect(draft.issues()).toEqual([expect.objectContaining({ message: "No.", line: expect.any(Number) })]);
    draft.setText(saved.replace('"query"', '"subscription"'));
    expect(draft.issues().some((issue) => issue.message === "No.")).toBe(false);
  });
});
