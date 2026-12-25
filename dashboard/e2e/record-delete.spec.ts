import pg from "pg";
import { test, expect, type APIRequestContext, type Page } from "./fixtures";
import { DB_URL } from "./auth-helper";
import { toastWith } from "./screen";

const COLLECTION = "test.e2e.recorddelete.item";

const TEST_LEXICON = {
  lexicon: 1,
  id: COLLECTION,
  defs: {
    main: {
      type: "record",
      key: "tid",
      record: {
        type: "object",
        properties: {
          title: { type: "string" },
        },
      },
    },
  },
};

async function seedRecords(
  request: APIRequestContext,
) {
  const lexResp = await request.post("/admin/lexicons", {
    data: { lexicon_json: TEST_LEXICON, backfill: false },
  });
  if (!lexResp.ok()) {
    const text = await lexResp.text();
    if (!text.includes("already exists")) {
      throw new Error(`Failed to seed lexicon: ${lexResp.status()} ${text}`);
    }
  }

  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    for (let i = 1; i <= 3; i++) {
      const uri = `at://did:plc:e2e-test-admin/${COLLECTION}/record-${i}`;
      const now = new Date().toISOString();
      // happyview_records is a view: it takes no ON CONFLICT, so replace the row.
      await client.query(
        `DELETE FROM happyview_records WHERE did = $1 AND collection = $2 AND rkey = $3`,
        ["did:plc:e2e-test-admin", COLLECTION, `record-${i}`],
      );
      await client.query(
        `INSERT INTO happyview_records (uri, did, collection, rkey, record, cid, indexed_at, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)`,
        [
          uri,
          "did:plc:e2e-test-admin",
          COLLECTION,
          `record-${i}`,
          JSON.stringify({ title: `Test Record ${i}` }),
          `cid-e2e-${i}`,
          now,
          now,
        ],
      );
    }
  } finally {
    await client.end();
  }
}

async function cleanupRecords(
  request: APIRequestContext,
) {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    await client.query("DELETE FROM happyview_records WHERE collection = $1", [
      COLLECTION,
    ]);
  } finally {
    await client.end();
  }
  await request.delete(`/admin/lexicons/${COLLECTION}`);
}

async function recordsList(page: Page) {
  await page.goto(`/dashboard/lexicons/${COLLECTION}/records`);
  const list = page.getByRole("list", { name: "Records" });
  await expect(list.getByRole("listitem")).toHaveCount(3);
  return list;
}

test.describe("Deleting records", () => {
  test.beforeEach(async ({ api }) => {
    await seedRecords(api);
  });

  test.afterEach(async ({ api }) => {
    await cleanupRecords(api);
  });

  test("one record is deleted from its sheet, after a confirmation", async ({ page }) => {
    const list = await recordsList(page);
    await list.getByRole("link", { name: "record-1", exact: true }).click();
    const sheet = page.locator("#record-sheet");
    await expect(sheet.getByRole("heading", { name: "record-1", level: 3 })).toBeVisible();

    const remove = sheet.getByRole("button", { name: "Delete record" });
    const dialog = page.getByRole("dialog", { name: "Delete record-1 from the index?" });
    await remove.click();
    await expect(dialog).toContainText("This removes it from this instance only.");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();

    await remove.click();
    await dialog.getByRole("button", { name: "Delete record" }).click();
    await expect(sheet).toBeHidden();
    await expect(list.getByRole("listitem")).toHaveCount(2);
    await expect(list.getByRole("link", { name: "record-1", exact: true })).toHaveCount(0);
  });

  test("a page of records is deleted together", async ({ page }) => {
    const list = await recordsList(page);
    // The box's label becomes the count once it's checked.
    await page.getByRole("checkbox", { name: "Select all on this page" }).click();
    await expect(page.getByRole("checkbox", { name: "3 selected" })).toBeChecked();
    await page.getByRole("button", { name: "Delete 3" }).click();
    const dialog = page.getByRole("dialog", { name: "Delete 3 records from the index?" });
    await dialog.getByRole("button", { name: "Delete records" }).click();
    await expect(toastWith(page, "Deleted 3 records.")).toBeVisible();
    await expect(list.getByRole("listitem")).toHaveCount(0);
  });
});
