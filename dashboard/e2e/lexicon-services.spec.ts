import { test, expect, type APIRequestContext, type Page } from "./fixtures";
import { setServiceIdentityMode } from "./auth-helper";

const QUERY = "test.e2e.lexiconservices.listItems";
const FRAGMENT = "#lextest";

async function seedQuery(api: APIRequestContext) {
  const resp = await api.post("/admin/lexicons", {
    data: {
      lexicon_json: { lexicon: 1, id: QUERY, defs: { main: { type: "query", parameters: { type: "params", properties: { limit: { type: "integer" } } }, output: { encoding: "application/json" } } } },
      backfill: false,
    },
  });
  if (!resp.ok() && !(await resp.text()).includes("already exists")) throw new Error(`Failed to seed lexicon: ${resp.status()}`);
}

async function removeEntry(api: APIRequestContext) {
  const entries: { id: number; fragment_id: string }[] = await (await api.get("/admin/service-entries")).json();
  for (const entry of entries.filter((e) => e.fragment_id === FRAGMENT)) await api.delete(`/admin/service-entries/${entry.id}`);
}

/** A service that routes only the query lexicon. */
async function addEntry(api: APIRequestContext) {
  expect((await api.post("/admin/service-entries", { data: { fragment_id: FRAGMENT, service_type: "TestView" } })).ok()).toBe(true);
  const entries: { id: number; fragment_id: string }[] = await (await api.get("/admin/service-entries")).json();
  const id = entries.find((e) => e.fragment_id === FRAGMENT)!.id;
  expect((await api.put(`/admin/service-entries/${id}`, { data: { access_mode: "specific" } })).ok()).toBe(true);
  expect((await api.post(`/admin/service-entries/${id}/xrpcs`, { data: { lexicon_ids: [QUERY] } })).ok()).toBe(true);
}

const servicesSection = (page: Page) => page.getByRole("region", { name: "services" });

test.describe("A lexicon's services", () => {
  test.beforeAll(async ({ api }) => {
    await setServiceIdentityMode("did_web", { did: "did:web:localhost" });
    await seedQuery(api);
  });

  test.beforeEach(async ({ api }) => {
    await removeEntry(api);
  });

  test.afterAll(async ({ api }) => {
    await removeEntry(api);
    await api.delete(`/admin/lexicons/${QUERY}`);
  });

  test("a query routed through no service says so", async ({ page }) => {
    await page.goto(`/dashboard/lexicons/${QUERY}/settings`);
    await expect(servicesSection(page)).toContainText("Not routed through any service in the DID document.");
  });

  test("a service that routes the query is listed, and removing it unbinds only this lexicon", async ({ page, api }) => {
    await addEntry(api);
    await page.goto(`/dashboard/lexicons/${QUERY}/settings`);
    const row = servicesSection(page).getByRole("row").filter({ has: page.getByRole("rowheader", { name: FRAGMENT, exact: true }) });
    await expect(row).toContainText("TestView");
    await expect(row).toContainText("Specific");

    await row.getByRole("button", { name: `Remove ${FRAGMENT} from this lexicon` }).click();
    const dialog = page.getByRole("dialog", { name: `Remove ${FRAGMENT} from this lexicon?` });
    await expect(dialog).toContainText("The service stays in the DID document for other lexicons.");
    await dialog.getByRole("button", { name: "Remove service" }).click();
    await expect(servicesSection(page)).toContainText("Not routed through any service in the DID document.");

    const entries: { fragment_id: string }[] = await (await api.get("/admin/service-entries")).json();
    expect(entries.some((e) => e.fragment_id === FRAGMENT)).toBe(true);
  });
});
