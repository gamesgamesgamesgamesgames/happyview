import { test, expect, type APIRequestContext, type Page } from "./fixtures";
import { setServiceIdentityMode } from "./auth-helper";
import { toastWith } from "./screen";

const QUERY = "test.e2e.sientry.getThing";

const serviceRow = (page: Page, fragment: string) => page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: fragment, exact: true }) });

async function addService(page: Page, fragment: string, type: string) {
  await page.getByRole("button", { name: "Add service" }).click();
  const dialog = page.getByRole("dialog", { name: "Add a service" });
  await dialog.getByLabel("Fragment ID").fill(fragment);
  await dialog.getByLabel("Type").fill(type);
  await dialog.getByRole("button", { name: "Add service" }).click();
  await expect(toastWith(page, `Added ${fragment}.`)).toBeVisible();
  await expect(serviceRow(page, fragment)).toBeVisible();
}

async function removeService(page: Page, fragment: string) {
  await page.getByRole("button", { name: `Remove ${fragment}` }).click();
  const dialog = page.getByRole("dialog", { name: `Remove ${fragment}?` });
  await dialog.getByRole("button", { name: "Remove service" }).click();
  await expect(serviceRow(page, fragment)).toHaveCount(0);
}

/** The entries these tests add, should a failed run have left them. */
async function removeServices(api: APIRequestContext) {
  const entries: { id: number; fragment_id: string }[] = await (await api.get("/admin/service-entries")).json();
  for (const entry of entries.filter((e) => ["#e2esheet", "#testentry"].includes(e.fragment_id))) await api.delete(`/admin/service-entries/${entry.id}`);
}

test.describe("Service identity", () => {
  test.beforeAll(async ({ api }) => {
    const resp = await api.post("/admin/lexicons", {
      data: { lexicon_json: { lexicon: 1, id: QUERY, defs: { main: { type: "query", output: { encoding: "application/json" } } } }, backfill: false },
    });
    if (!resp.ok() && !(await resp.text()).includes("already exists")) throw new Error(`Failed to seed lexicon: ${resp.status()}`);
  });

  test.beforeEach(async ({ page, api }) => {
    await setServiceIdentityMode("did_web", { did: "did:web:localhost" });
    await removeServices(api);
    await page.goto("/dashboard/service-identity");
  });

  // Every spec after this one expects the instance set up.
  test.afterAll(async ({ api }) => {
    await setServiceIdentityMode("did_web", { did: "did:web:localhost" });
    await removeServices(api);
    await api.delete(`/admin/lexicons/${QUERY}`);
  });

  test("a service's XRPC access can be narrowed to chosen lexicons, and is kept", async ({ page }) => {
    await addService(page, "#e2esheet", "TestView");
    await expect(serviceRow(page, "#e2esheet")).toContainText("All");

    const openAccess = async () => {
      await page.getByRole("button", { name: "XRPC access for #e2esheet" }).click();
      const dialog = page.getByRole("dialog", { name: "XRPC access for #e2esheet" });
      await expect(dialog).toBeVisible();
      return dialog;
    };
    let dialog = await openAccess();
    await dialog.getByLabel("Only these XRPCs").check();
    await dialog.getByRole("searchbox", { name: "Search lexicons" }).fill("test.e2e.sientry");
    await dialog.getByRole("checkbox", { name: QUERY }).check();
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog).toBeHidden();
    await expect(serviceRow(page, "#e2esheet")).toContainText("Specific");

    await page.reload();
    dialog = await openAccess();
    await expect(dialog.getByLabel("Only these XRPCs")).toBeChecked();
    await expect(dialog.getByRole("checkbox", { name: QUERY })).toBeChecked();
    await dialog.getByRole("button", { name: "Cancel" }).click();

    await removeService(page, "#e2esheet");
  });

  test("a service is added and removed", async ({ page }) => {
    await addService(page, "#testentry", "TestAppView");
    await removeService(page, "#testentry");
  });

  test("an attached account can be signed in again", async ({ page }) => {
    await setServiceIdentityMode("attach_account", { did: "did:plc:e2e-reauth-test", attachedAccountDid: "did:plc:e2e-attached-account" });
    await page.reload();
    await expect(page.getByRole("region", { name: "account sign-in" }).getByRole("button", { name: "Sign in again" })).toBeVisible();
  });

  test("a did:web identity has no account to sign in again", async ({ page }) => {
    await expect(page.getByRole("heading", { name: "Service Identity", level: 1 })).toBeVisible();
    await expect(page.getByRole("button", { name: "Sign in again" })).toHaveCount(0);
  });

  test("changing the mode starts the new mode's setup here", async ({ page }) => {
    await page.getByRole("button", { name: "Change mode" }).click();
    const sheet = page.getByRole("dialog", { name: "Change the identity mode" });
    await expect(sheet).toContainText("The identity starts over, and setup runs again for the mode you choose.");
    await sheet.getByRole("textbox", { name: "Type did:web:localhost to continue" }).fill("did:web:localhost");
    await sheet.getByRole("button", { name: "Continue" }).click();
    await sheet.getByRole("radio", { name: "Create a new network identity" }).check();
    await sheet.getByRole("button", { name: "Change mode" }).click();
    await expect(sheet).toBeHidden();
    await expect(page).toHaveURL(/\/dashboard\/service-identity$/);
    await expect(page.getByRole("button", { name: "Register the DID" })).toBeVisible();
  });
});
