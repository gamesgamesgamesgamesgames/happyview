import { test, expect } from "./fixtures";

/**
 * The catalogue lists every publisher's plugins. Only the official
 * publisher's carry the badge, so a plugin anyone could have published never
 * reads as HappyProto's. A project its publisher retired is not offered.
 */
test("the catalogue badges the official plugin only and hides retired ones", async ({
  page,
}) => {
  await page.route("**/admin/plugins/official", (route) =>
    route.fulfill({
      json: {
        plugins: [
          {
            id: "lua",
            name: "Lua",
            description: null,
            icon_url: null,
            publisher_did: "did:plc:mo7vq4jbioxwafy5zkcc3eux",
            plugin_type: "interpreter",
            latest_version: "1.2.0",
            channels: {
              latest: {
                version: "1.2.0",
                state: "active",
                installable: true,
                availability: "available",
              },
            },
            lifecycle_state: "active",
            official: true,
            banner_url: null,
            releases: [],
            sections: {},
          },
          {
            id: "extra",
            name: "Extra",
            description: null,
            icon_url: null,
            publisher_did: "did:plc:someoneelse",
            plugin_type: "library",
            // A project whose `latest` points nowhere still lists.
            latest_version: null,
            channels: {
              beta: {
                version: "9.0.0-beta.1",
                state: "active",
                installable: true,
                availability: "available",
              },
            },
            lifecycle_state: "active",
            official: false,
            banner_url: null,
            releases: [],
            sections: {},
          },
          {
            id: "gone",
            name: "Gone",
            description: null,
            icon_url: null,
            publisher_did: "did:plc:mo7vq4jbioxwafy5zkcc3eux",
            plugin_type: "library",
            latest_version: "1.0.0",
            channels: {
              latest: {
                version: "1.0.0",
                state: "retired",
                installable: false,
                availability: "available",
              },
            },
            lifecycle_state: "retired",
            official: true,
            banner_url: null,
            releases: [],
            sections: {},
          },
        ],
        last_refreshed_at: null,
      },
    }),
  );
  // Nothing installed, so the catalogue hides none of it: the page leaves
  // out what is already installed unless asked to show it.
  await page.route(/\/admin\/plugins(\?.*)?$/, (route) =>
    route.fulfill({ json: { plugins: [], encryption_configured: true } }),
  );
  await page.goto("/dashboard/plugins/add");
  const cards = page.getByRole("list", { name: "Registry plugins" }).getByRole("listitem");
  const official = cards.filter({ has: page.getByRole("link", { name: "Lua", exact: true }) });
  const other = cards.filter({ has: page.getByRole("link", { name: "Extra", exact: true }) });
  await expect(official).toBeVisible();
  await expect(other).toBeVisible();
  await expect(official.getByText("official", { exact: true })).toBeVisible();
  await expect(other.getByText("official", { exact: true })).toHaveCount(0);
  await expect(other.getByText("no latest release", { exact: true })).toBeVisible();
  await expect(page.getByText("Gone", { exact: true })).toHaveCount(0);
});
