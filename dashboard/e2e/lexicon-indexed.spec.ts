import { test, expect, type APIRequestContext } from "./fixtures";

const NSID = "test.e2e.lexiconindexed.toggle";
const LEXICON = {
  lexicon: 1,
  id: NSID,
  defs: {
    main: {
      type: "record",
      key: "tid",
      record: { type: "object", properties: { title: { type: "string" } } },
    },
  },
};

async function stored(api: APIRequestContext) {
  const resp = await api.get(`/admin/lexicons/${NSID}`);
  expect(resp.ok()).toBeTruthy();
  return (await resp.json()) as { indexed: boolean; backfill: boolean; lexicon_json: unknown };
}

test.describe("Lexicon indexing", () => {
  test("the settings tab turns indexing off and on, keeping the rest", async ({ page, api }) => {
    await api.delete(`/admin/lexicons/${NSID}`);
    const created = await api.post("/admin/lexicons", { data: { lexicon_json: LEXICON, backfill: false, indexed: true } });
    expect(created.status()).toBe(201);

    await page.goto(`/dashboard/lexicons/${NSID}/settings`);
    const toggle = page.getByRole("switch", { name: "Index records from the network" });
    const save = page.getByRole("region", { name: "Save settings" }).getByRole("button", { name: "Save" });
    await expect(toggle).toBeChecked();
    await toggle.click();
    await expect(toggle).not.toBeChecked();
    await save.click();
    await expect.poll(async () => (await stored(api)).indexed).toBe(false);
    const off = await stored(api);
    expect(off.backfill).toBe(false);
    expect(off.lexicon_json).toEqual(LEXICON);

    await page.reload();
    await expect(toggle).not.toBeChecked();
    await toggle.click();
    await save.click();
    await expect.poll(async () => (await stored(api)).indexed).toBe(true);

    await api.delete(`/admin/lexicons/${NSID}`);
  });
});
