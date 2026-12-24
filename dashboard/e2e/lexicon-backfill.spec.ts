import { test, expect, type APIRequestContext } from "./fixtures";

const lexicon = (id: string) => ({ lexicon: 1, id, defs: { main: { type: "record", key: "tid", record: { type: "object", properties: { title: { type: "string" } } } } } });

// Backfill jobs outlive their lexicon, so counts are compared within one test.
async function jobCountForCollection(api: APIRequestContext, collection: string) {
  const resp = await api.get("/admin/backfill/status");
  expect(resp.ok()).toBeTruthy();
  const jobs = (await resp.json()) as { collection: string | null }[];
  return jobs.filter((j) => j.collection === collection).length;
}

test.describe("Lexicon-triggered backfill", () => {
  test("uploading a record lexicon starts a backfill that Jobs lists under its collection", async ({ page, api }) => {
    const id = "test.e2e.lexiconbackfill.created";
    // Only a first upload starts one.
    await api.delete(`/admin/lexicons/${id}`);
    const resp = await api.post("/admin/lexicons", { data: { lexicon_json: lexicon(id), backfill: true } });
    expect(resp.status()).toBe(201);
    const jobId = (await resp.json()).backfill_job_id as string;
    expect(jobId).toBeTruthy();

    try {
      await page.goto("/dashboard/jobs");
      await page.getByRole("searchbox", { name: "Search" }).fill(id);
      const row = page.getByRole("list", { name: "Jobs" }).getByRole("listitem").filter({ hasText: jobId });
      await expect(row).toBeVisible();
      await expect(row).toContainText(id);
    } finally {
      await api.delete(`/admin/lexicons/${id}`);
    }
  });

  test("uploading the same lexicon again adds no second job", async ({ api }) => {
    const id = "test.e2e.lexiconbackfill.reupload";
    await api.delete(`/admin/lexicons/${id}`);
    const first = await api.post("/admin/lexicons", { data: { lexicon_json: lexicon(id), backfill: true } });
    expect(first.status()).toBe(201);
    expect((await first.json()).backfill_job_id).toBeTruthy();
    const before = await jobCountForCollection(api, id);

    const second = await api.post("/admin/lexicons", { data: { lexicon_json: lexicon(id), backfill: true } });
    expect(second.status()).toBe(200);
    expect((await second.json()).backfill_job_id).toBeNull();
    expect(await jobCountForCollection(api, id)).toBe(before);
    await api.delete(`/admin/lexicons/${id}`);
  });
});
