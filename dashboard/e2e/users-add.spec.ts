import { test, expect, type APIRequestContext, type Page } from "./fixtures";

/**
 * Regression coverage for issue #85.
 *
 * The Add User field was named `did`, and before the fix it was stored
 * verbatim, so typing a handle produced a row whose `did` column held a
 * handle. Nothing failed at that point: the user appeared in the list, and the
 * damage only surfaced later at login, where authorization matches the DID in
 * the OAuth session exactly and the row could never match.
 *
 * That is why these tests assert on what the row *becomes*, not merely that the
 * request was accepted.
 */

/**
 * Synthetic DIDs have no DID document, so the real resolve endpoint refuses
 * them. Handles fall through to the server so resolution failures stay real.
 */
async function mockSyntheticDidResolution(page: Page) {
  await page.route("**/admin/identity/resolve?**", (route) => {
    const identifier = new URL(route.request().url()).searchParams.get("identifier");
    if (identifier?.startsWith("did:plc:e2e")) return route.fulfill({ json: { did: identifier, handle: null } });
    return route.fallback();
  });
}

const dialog = (page: Page) => page.getByRole("dialog", { name: "Add a team member" });

async function enterAccount(page: Page, identifier: string) {
  await page.getByRole("button", { name: "Add member" }).click();
  await dialog(page).getByRole("combobox", { name: "Handle or DID" }).fill(identifier);
}

async function addAccount(page: Page, did: string) {
  await enterAccount(page, did);
  await expect(dialog(page).getByText(`Confirmed: ${did}.`)).toBeVisible();
  await dialog(page).getByRole("button", { name: "Add member" }).click();
}

async function storedDids(api: APIRequestContext): Promise<string[]> {
  const resp = await api.get("/admin/users");
  expect(resp.ok()).toBeTruthy();
  return ((await resp.json()) as { did: string }[]).map((u) => u.did);
}

test.describe("Adding a team member", () => {
  test.beforeEach(async ({ page }) => {
    await mockSyntheticDidResolution(page);
    await page.goto("/dashboard/team");
  });

  test("the field takes a handle, not only a DID", async ({ page }) => {
    await page.getByRole("button", { name: "Add member" }).click();
    // The label is the whole discoverability fix: operators typed handles into
    // a field labelled "DID" because nothing told them not to.
    const field = dialog(page).getByRole("combobox", { name: "Handle or DID" });
    await expect(field).toBeVisible();
    await expect(field).toHaveAttribute("placeholder", "alice.example.com");
  });

  test("adding by DID stores that exact DID", async ({ page, api }) => {
    const did = `did:plc:e2eadduser${Date.now()}`;
    await addAccount(page, did);
    await expect(dialog(page)).toBeHidden();
    await expect(page.getByRole("list", { name: "Team" }).getByText(did, { exact: true })).toBeVisible();
    expect(await storedDids(api)).toContain(did);
  });

  test("a handle that can't be resolved is refused, and no member is created", async ({ page, api }) => {
    // `.invalid` is reserved as permanently non-resolvable (RFC 2606), so this
    // fails at resolution rather than depending on what happens to be
    // registered.
    const handle = "nonexistent-handle.invalid";
    await enterAccount(page, handle);
    await expect(dialog(page).getByRole("button", { name: "Check again" })).toBeVisible();
    await expect(dialog(page).getByRole("button", { name: "Add member" })).toBeDisabled();

    await page.keyboard.press("Escape");
    await page.reload();
    await expect(page.getByText(handle, { exact: true })).toHaveCount(0);
    expect(await storedDids(api)).not.toContain(handle);
  });

  test("adding the same account twice says it already exists, rather than a server error", async ({ page }) => {
    const did = `did:plc:e2eduplicate${Date.now()}`;
    await addAccount(page, did);
    await expect(dialog(page)).toBeHidden();

    await addAccount(page, did);
    await expect(dialog(page).locator("[data-slot=error]")).toHaveText(`user '${did}' already exists`);
  });
});
