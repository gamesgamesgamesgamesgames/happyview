import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import type { Publication } from "../../data/types";
import { canPublishNow, lexiconTabs, offersPublish, publishLabel, readOnlyReason, unpublishEffect } from "./rules";

const NS = "games.gamesgamesgamesgames";
const published = (status: Publication["status"], extra: Partial<Publication> = {}): Publication => ({ status, autoPublish: true, destination: { did: "did:plc:dest", handle: "dest.example" }, ...extra });

describe("records, plugin lexicons, and publishing", () => {
  test("publishing again is offered when something is pending or the last attempt failed", () => {
    expect(canPublishNow(published("current"))).toBe(false);
    expect(canPublishNow(published("current", { lastError: { message: "502" } }))).toBe(true);
    expect(canPublishNow(published("withdrawn"))).toBe(true);
    expect(canPublishNow(published("target_unavailable"))).toBe(false);
    expect(publishLabel(published("unpublished"))).toBe("Publish now");
    expect(publishLabel(published("moved"))).toBe("Republish");
    expect(offersPublish(published("no_rule"))).toBe(false);
    expect(offersPublish(published("target_unavailable"))).toBe(true);
    expect(unpublishEffect(published("current"))).toBe(
      "This deletes its schema record from dest.example, so other apps can't resolve this lexicon any more. Automatic publishing skips it until it's published by hand.",
    );
    expect(unpublishEffect(published("moved", { publishedTo: "did:plc:old", autoPublish: false }))).toBe(
      "This deletes its schema record from did:plc:old, so other apps can't resolve this lexicon any more.",
    );
  });

  test("a plugin's lexicon is read-only and has no Publishing tab", () => {
    expect(readOnlyReason({ source: "plugin", plugin: { id: "search" } })).toBe("Installed with the search plugin. It changes when the plugin ships a new version.");
    expect(lexiconTabs({ type: "record", source: "plugin" })).toEqual(["details", "json", "scripts", "records", "settings"]);
  });

  test("the fixtures start collection jobs and refuse to delete a plugin's lexicon", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    expect(await api.recordDeletion(`${NS}.platform`)).toEqual({ count: 214, deletable: true, reason: null });
    const { jobId } = await api.reconcileCollection(`${NS}.platform`, { apply: false });
    expect((await api.getJob(jobId)).input).toEqual({ collection: `${NS}.platform`, dry_run: true });
    const deleting = await api.deleteCollectionRecords(`${NS}.platform`);
    expect((await api.getJob(deleting.jobId)).type).toBe("happyview.delete-collection");
    expect(await api.deleteLexicon("com.example.search.doc", "plugin").catch((cause: Error) => cause.message)).toContain("owned by the plugin");
  });

  test("adding a record lexicon can skip its backfill, and a network one too", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const doc = { lexicon: 1, id: "com.example.thing", defs: { main: { type: "record", key: "tid", record: { type: "object", properties: {} } } } };
    expect((await api.saveLexicon(doc, { create: true, indexed: true, backfill: false })).backfillJobId).toBeNull();
    expect((await api.getLexicon("com.example.thing")).backfill).toBe(false);
    expect((await api.addNetworkLexicon("app.bsky.feed.post", { indexed: true, backfill: false })).backfillJobId).toBeNull();

    const calls: string[] = [];
    const send = async ({ method, path, json }: AdminRequest) => {
      calls.push(`${method} ${path}${json ? ` ${JSON.stringify(json)}` : ""}`);
      if (method === "GET" && path === "/admin/lexicons/com.example.thing") return new Response(JSON.stringify({ error: "not found" }), { status: 404 });
      if (method === "GET") return new Response(JSON.stringify({ id: "app.bsky.feed.post", revision: 1, lexicon_type: "record", indexed: false, layer: "network", created_at: null, updated_at: null }), { status: 200 });
      return new Response(JSON.stringify({ id: "com.example.thing", nsid: "app.bsky.feed.post", authority_did: "did:a", revision: 1, backfill_job_id: null }), { status: 200 });
    };
    const wire = createHappyViewAdapter({ send });
    await wire.saveLexicon(doc, { create: true, indexed: false, backfill: false });
    expect(calls).toContain(`POST /admin/lexicons ${JSON.stringify({ lexicon_json: doc, backfill: false, indexed: false })}`);
    await wire.addNetworkLexicon("app.bsky.feed.post", { indexed: true, backfill: false });
    expect(calls).toContain('POST /admin/network-lexicons {"nsid":"app.bsky.feed.post","indexed":true,"backfill":false}');
    await wire.refetchNetworkLexicon("app.bsky.feed.post");
    expect(calls.at(-1)).toBe('POST /admin/network-lexicons {"nsid":"app.bsky.feed.post","indexed":false,"backfill":false}');
  });

  test("the adapter maps plugin owners, publish failures, and the collection routes", async () => {
    const calls: string[] = [];
    const routes: Record<string, unknown> = {
      "GET /admin/lexicons/com.example.doc": {
        id: "com.example.doc",
        revision: 2,
        lexicon_type: "record",
        backfill: false,
        indexed: true,
        layer: "plugin",
        plugin_id: "search",
        plugin_dropped_at: "2026-12-20 10:00:00",
        last_fetched_at: null,
        authority_did: null,
        shadows_stored: false,
        created_at: null,
        updated_at: null,
        lexicon_json: { lexicon: 1, id: "com.example.doc", defs: {} },
      },
      "GET /admin/lexicon-publishing": {
        lexicons: [
          {
            nsid: "com.example.doc",
            rule_id: "r",
            rule_pattern: "com.example.*",
            auto_publish: true,
            target: { did: "did:plc:new", handle: null, unavailable_reason: null, can_unpublish: true },
            status: "moved",
            publication: { did: "did:plc:old", published_at: "2026-12-01T00:00:00Z", last_error: "PDS down", last_attempt_at: "2026-12-22 08:00:00" },
          },
          { nsid: "com.example.other", rule_id: "r", rule_pattern: "com.example.*", auto_publish: true, target: null, status: "unpublished", publication: null },
        ],
      },
      "GET /admin/lexicon-publishing/dns/com.example.doc": { authority: "example.com", record_name: "_lexicon.example.com", did: "did:plc:new", expected_did: "did:plc:new", error: null },
      "GET /admin/lexicons/com.example.doc/record-count": { count: 9, deletable: false, not_deletable_reason: "shared store" },
    };
    const send = async ({ method, path, query, json }: AdminRequest) => {
      const url = query && query.toString() ? `${path}?${query}` : path;
      calls.push(`${method} ${url}${json ? ` ${JSON.stringify(json)}` : ""}`);
      if (method === "DELETE" || method === "POST") return new Response(JSON.stringify({ job_id: "j1" }), { status: 202 });
      const body = routes[`${method} ${path}`];
      return body ? new Response(JSON.stringify(body), { status: 200 }) : new Response(JSON.stringify({ error: "not found" }), { status: 404 });
    };
    const api = createHappyViewAdapter({ send });
    const lexicon = await api.getLexicon("com.example.doc");
    expect(lexicon).toMatchObject({ source: "plugin", plugin: { id: "search", droppedAt: "2026-12-20T10:00:00Z" }, backfill: false });
    expect(lexicon.publication).toMatchObject({ status: "moved", publishedTo: "did:plc:old", canUnpublish: true, lastError: { message: "PDS down", at: "2026-12-22T08:00:00Z" } });
    expect(lexicon.resolution).toEqual({ name: "_lexicon.example.com", expected: "did=did:plc:new", found: "did=did:plc:new", error: undefined, covers: 2 });
    expect(await api.recordDeletion("com.example.doc")).toEqual({ count: 9, deletable: false, reason: "shared store" });
    expect(await api.deleteCollectionRecords("com.example.doc")).toEqual({ jobId: "j1" });
    expect(calls).toContain("DELETE /admin/records/collection?collection=com.example.doc");
    expect(await api.reconcileCollection("com.example.doc", { apply: true })).toEqual({ jobId: "j1" });
    expect(calls).toContain('POST /admin/records/collection/reconcile {"collection":"com.example.doc","dry_run":false}');
  });
});
