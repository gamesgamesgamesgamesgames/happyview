import { test, expect, type APIRequestContext, type Page } from "./fixtures";

// client_id_url is unique, so a copy carries every other field and leaves that one for the operator.

const SOURCE_NAME = "Prefill Source";
const SOURCE_SCOPE = "repo:com.example.post";

const SOURCE = {
  name: SOURCE_NAME,
  client_id_url: "https://duplicate-source.e2e.invalid/oauth-client-metadata.json",
  client_uri: "https://duplicate-source.e2e.invalid",
  redirect_uris: ["https://duplicate-source.e2e.invalid/callback"],
  scopes: `atproto ${SOURCE_SCOPE}`,
  client_type: "public",
  allowed_origins: ["https://duplicate-source.e2e.invalid"],
  rate_limit_capacity: 42,
  rate_limit_refill_rate: 3.5,
};

const COPY_CLIENT_ID_URL = "https://duplicate-copy.e2e.invalid/oauth-client-metadata.json";

type Client = Record<string, unknown> & { id: string; name: string };

async function clients(api: APIRequestContext): Promise<Client[]> {
  const resp = await api.get("/admin/api-clients");
  if (!resp.ok()) return [];
  const body = (await resp.json()) as Client[] | { api_clients: Client[] };
  return Array.isArray(body) ? body : body.api_clients;
}

async function deleteClientsNamed(api: APIRequestContext, prefix: string) {
  for (const client of await clients(api)) {
    if (client.name.startsWith(prefix)) await api.delete(`/admin/api-clients/${client.id}`);
  }
}

const card = (page: Page, name: string) =>
  page.getByRole("list", { name: "API clients" }).getByRole("listitem").filter({ has: page.getByRole("heading", { name, exact: true }) });

test.describe("Duplicate API client", () => {
  test.beforeEach(async ({ page, api }) => {
    await deleteClientsNamed(api, SOURCE_NAME);
    const created = await api.post("/admin/api-clients", { data: SOURCE });
    expect(created.status()).toBe(201);
    await page.goto("/dashboard/api/clients");
    await expect(card(page, SOURCE_NAME)).toBeVisible();
  });

  test.afterEach(async ({ api }) => {
    await deleteClientsNamed(api, SOURCE_NAME);
  });

  async function openDuplicate(page: Page) {
    await card(page, SOURCE_NAME).getByRole("button", { name: `More actions for ${SOURCE_NAME}` }).click();
    await page.getByRole("menuitem", { name: "Duplicate" }).click();
    const dialog = page.getByRole("dialog", { name: `Register a copy of ${SOURCE_NAME}` });
    await expect(dialog).toBeVisible();
    return dialog;
  }

  test("prefills every field from the source client", async ({ page }) => {
    const dialog = await openDuplicate(page);
    await expect(dialog.getByLabel("Name", { exact: true })).toHaveValue(`${SOURCE_NAME} (copy)`);
    await expect(dialog.getByLabel("Home URL")).toHaveValue(SOURCE.client_uri);
    await expect(dialog.getByRole("textbox", { name: "Redirect URI 1" })).toHaveValue(SOURCE.redirect_uris[0]!);
    await expect(dialog.getByLabel("Scopes")).toHaveValue(new RegExp(SOURCE_SCOPE));
    await expect(dialog.getByRole("textbox", { name: "Allowed origin 1" })).toHaveValue(SOURCE.allowed_origins[0]!);
    await expect(dialog.getByRole("radio", { name: "Custom" })).toBeChecked();
    await expect(dialog.getByLabel("Bucket size")).toHaveValue(String(SOURCE.rate_limit_capacity));
    await expect(dialog.getByLabel("Refill rate")).toHaveValue(String(SOURCE.rate_limit_refill_rate));
    await expect(dialog.getByRole("radio", { name: /^public/ })).toBeChecked();
  });

  test("leaves the client metadata URL blank, since it must be unique", async ({ page }) => {
    const dialog = await openDuplicate(page);
    const url = dialog.getByLabel("Client metadata URL");
    await expect(url).toHaveValue("");
    await expect(url).toHaveAccessibleDescription("Each client needs its own.");
  });

  test("registers a client carrying the source's settings", async ({ page, api }) => {
    const dialog = await openDuplicate(page);
    await dialog.getByLabel("Client metadata URL").fill(COPY_CLIENT_ID_URL);
    const owner = dialog.getByRole("radio", { name: "My own app" });
    if (await owner.isVisible()) await owner.check();
    await dialog.getByRole("button", { name: "Register client" }).click();

    const registered = page.getByRole("dialog", { name: `${SOURCE_NAME} (copy) is registered` });
    await expect(registered).toBeVisible();
    await registered.getByRole("button", { name: "Done" }).click();
    await expect(card(page, `${SOURCE_NAME} (copy)`)).toBeVisible();

    const copy = (await clients(api)).find((c) => c.name === `${SOURCE_NAME} (copy)`);
    expect(copy).toMatchObject({
      client_id_url: COPY_CLIENT_ID_URL,
      client_uri: SOURCE.client_uri,
      client_type: "public",
      scopes: SOURCE.scopes,
      redirect_uris: SOURCE.redirect_uris,
      allowed_origins: SOURCE.allowed_origins,
      rate_limit_capacity: SOURCE.rate_limit_capacity,
      rate_limit_refill_rate: SOURCE.rate_limit_refill_rate,
    });
  });
});
