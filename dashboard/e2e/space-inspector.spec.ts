import pg from "pg";
import { test, expect, type APIRequestContext, type Page } from "./fixtures";
import { DB_URL } from "./auth-helper";
import { fact } from "./screen";
import { adminApi } from "./session";

async function getSetting(key: string): Promise<string | null> {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    const { rows } = await client.query(
      "SELECT value FROM happyview_instance_settings WHERE key = $1",
      [key],
    );
    return rows[0]?.value ?? null;
  } finally {
    await client.end();
  }
}

// Ends every grant still active, so one test's grant can't unlock the next
// test's space (every space here shares the test admin as creator).
async function revokeOpenGrants() {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    await client.query(
      "UPDATE happyview_space_access_grants SET revoked_at = $1 WHERE revoked_at IS NULL",
      [new Date().toISOString()],
    );
  } finally {
    await client.end();
  }
}

async function setSetting(key: string, value: string | null) {
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    if (value === null) {
      await client.query(
        "DELETE FROM happyview_instance_settings WHERE key = $1",
        [key],
      );
    } else {
      await client.query(
        `INSERT INTO happyview_instance_settings (key, value, updated_at)
         VALUES ($1, $2, $3)
         ON CONFLICT (key) DO UPDATE SET value = $2, updated_at = $3`,
        [key, value, new Date().toISOString()],
      );
    }
  } finally {
    await client.end();
  }
}

async function createSpace(xrpc: APIRequestContext): Promise<{ uri: string; id: string; creatorDid: string }> {
  const resp = await xrpc.post("/xrpc/com.atproto.space.createSpace", {
    data: {
      spaceType: "com.example.inspector",
      skey: `inspector-${Date.now()}`,
      policy: { $type: "com.atproto.memberspace.policy" },
    },
  });
  expect(resp.ok(), await resp.text()).toBe(true);
  const { uri } = await resp.json();
  return { uri, ...(await spaceRowFor(uri)) };
}

/**
 * A space's internal id and creator, read from the database. The admin spaces
 * API is closed while the inspector is off, and some tests create a space in
 * that state. The creator differs from the DID in the URI, which is the space's
 * authority.
 */
async function spaceRowFor(
  uri: string,
): Promise<{ id: string; creatorDid: string }> {
  const [did, , typeNsid, skey] = uri.replace(/^at:\/\//, "").split("/");
  const client = new pg.Client(DB_URL);
  await client.connect();
  try {
    const { rows } = await client.query(
      "SELECT id, creator_did FROM happyview_spaces WHERE did = $1 AND type_nsid = $2 AND skey = $3",
      [did, typeNsid, skey],
    );
    return { id: rows[0].id, creatorDid: rows[0].creator_did };
  } finally {
    await client.end();
  }
}

/** Request access with a reason, from the dialog the page opened. */
async function grantAccess(page: Page, reason: string) {
  const dialog = page.getByRole("dialog", { name: "Request access" });
  const grant = dialog.getByRole("button", { name: "Grant access" });
  await expect(grant).toBeDisabled();
  await dialog.getByLabel("Reason").fill(reason);
  await grant.click();
  await expect(dialog).toBeHidden();
}

const banner = (page: Page) => page.getByRole("region", { name: "Access" });

test.describe("Space inspector", () => {
  let xrpc: APIRequestContext;
  let spaceUri: string | null = null;
  let spacesSetting: string | null = null;

  test.beforeAll(async ({ adminAccount }) => {
    spacesSetting = await getSetting("feature.spaces_enabled");
    // The session cookie counts on XRPC only on a request from the instance's own pages.
    xrpc = await adminApi(adminAccount.did, { "sec-fetch-site": "same-origin" });
  });

  test.afterAll(async () => {
    await setSetting("feature.spaces_enabled", spacesSetting);
    await xrpc.dispose();
  });

  test.beforeEach(async () => {
    await setSetting("feature.spaces_enabled", "true");
  });

  test.afterEach(async () => {
    await setSetting("feature.space_inspector_enabled", null);
    await revokeOpenGrants();
    if (spaceUri) {
      await xrpc.post("/xrpc/com.atproto.space.deleteSpace", { data: { space: spaceUri } });
      spaceUri = null;
    }
  });

  test("records stay locked while the inspector is off", async ({ page }) => {
    const { uri, id } = await createSpace(xrpc);
    spaceUri = uri;
    await page.goto(`/dashboard/spaces/${encodeURIComponent(id)}/records`);
    await expect(page.getByRole("heading", { name: "The space inspector is off" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Request access" })).toHaveCount(0);
  });

  test("accounts show their handle, and a DID without one shows the DID", async ({ page }) => {
    await setSetting("feature.space_inspector_enabled", "true");
    const { uri, id, creatorDid } = await createSpace(xrpc);
    spaceUri = uri;
    const authorityDid = uri.replace(/^at:\/\//, "").split("/")[0]!;
    await page.route("**/admin/identity/resolve?**", (route) => {
      const did = new URL(route.request().url()).searchParams.get("identifier");
      return route.fulfill({ json: { did, handle: did === creatorDid ? "creator.test" : null } });
    });
    await page.goto(`/dashboard/spaces/${encodeURIComponent(id)}`);
    const main = page.locator("main");
    await expect(fact(main, "created by")).toHaveText("@creator.test");
    await expect(fact(main, "created by").locator("[title]")).toHaveAttribute("title", creatorDid);
    if (authorityDid !== creatorDid) await expect(fact(main, "authority")).toHaveText(authorityDid);
  });

  test("requesting access unlocks records and ending it locks them again", async ({ page }) => {
    await setSetting("feature.space_inspector_enabled", "true");
    const { uri, id } = await createSpace(xrpc);
    spaceUri = uri;
    await page.goto(`/dashboard/spaces/${encodeURIComponent(id)}/records`);
    await expect(page.getByRole("heading", { name: "This space is private to its members" })).toBeVisible();
    await page.getByRole("button", { name: "Request access" }).click();
    await grantAccess(page, "Report #1: checking a flagged thread");

    await expect(banner(page)).toContainText("Access to this space");
    await expect(banner(page)).toContainText("Report #1: checking a flagged thread");
    await expect(page.getByRole("heading", { name: "No records yet" })).toBeVisible();
    await banner(page).getByRole("button", { name: "End access" }).click();
    await expect(page.getByRole("button", { name: "Request access" })).toBeVisible();
  });

  test("an account's page lists its spaces before access and its records after", async ({ page }) => {
    await setSetting("feature.space_inspector_enabled", "true");
    const { uri, creatorDid } = await createSpace(xrpc);
    spaceUri = uri;
    await page.goto("/dashboard/spaces");
    await page.getByPlaceholder("Account handle or DID").fill(creatorDid);
    await page.getByRole("button", { name: "Open account" }).click();
    await expect(page).toHaveURL((url) => decodeURIComponent(url.pathname).replace(/\/$/, "") === `/dashboard/spaces/accounts/${creatorDid}`);
    await expect(page.getByText(uri)).toBeVisible();

    await page.getByRole("button", { name: "Request access" }).click();
    await grantAccess(page, "Report #2");
    await expect(banner(page)).toContainText(creatorDid);
    await expect(banner(page).getByRole("button", { name: "End access" })).toBeVisible();
  });

  test("a grant's event lists the reads made under it", async ({ page }) => {
    await setSetting("feature.space_inspector_enabled", "true");
    const { uri, id } = await createSpace(xrpc);
    spaceUri = uri;
    await page.goto(`/dashboard/spaces/${encodeURIComponent(id)}/records`);
    await page.getByRole("button", { name: "Request access" }).click();
    await grantAccess(page, "Report #3");
    await expect(page.getByRole("heading", { name: "No records yet" })).toBeVisible();

    await page.goto("/dashboard/observability/events");
    const event = page.getByRole("list", { name: "Events" }).getByRole("listitem").filter({ has: page.getByRole("heading", { name: "space.access_granted" }) }).first();
    await event.getByText("detail", { exact: true }).click();
    await expect(event.getByRole("heading", { name: "reads under this grant" })).toBeVisible();
    await expect(event).toContainText("list_records");
  });
});
