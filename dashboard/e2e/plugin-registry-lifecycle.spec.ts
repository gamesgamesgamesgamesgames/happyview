import { test, expect, type Page } from "./fixtures";
import { fact } from "./screen";

const OFFICIAL_DID = "did:plc:mo7vq4jbioxwafy5zkcc3eux";

function release(
  version: string,
  state = "active",
  reason: string | null = null,
) {
  return {
    version,
    name: `lua-v${version}`,
    published_at: "2026-10-01T00:00:00Z",
    body: "- faster",
    state,
    reason,
    suspect: false,
    installable: state === "active" || state === "deprecated",
    availability: "available",
    version_uri: `at://${OFFICIAL_DID}/software.release.version/${version}`,
    manifest_cid: "bafymanifest",
    package_cid: "bafypackage",
    manifest_blob_cid: "bafyblob",
  };
}

function registryInstall(overrides: Record<string, unknown> = {}) {
  return {
    id: "lua",
    name: "Lua",
    version: "1.0.0",
    description: null,
    icon_url: null,
    banner_url: null,
    source: "url",
    url: null,
    sha256: null,
    enabled: true,
    loaded: true,
    auth_type: "none",
    required_secrets: [],
    lexicons: [],
    dropped_lexicons: [],
    shipped_lexicons: [],
    record_scripts: [],
    beyond_consent: [],
    secrets_configured: true,
    loaded_at: null,
    update_available: true,
    latest_version: "1.1.0",
    latest_version_installable: true,
    latest_state: "active",
    pending_releases: [release("1.1.0")],
    registry: {
      did: OFFICIAL_DID,
      name: "lua",
      channel: "latest",
      version_uri: `at://${OFFICIAL_DID}/software.release.version/1.0.0`,
      installed_state: "active",
      installed_reason: null,
      channel_state: "active",
      unresolved: false,
    },
    plugin_type: "interpreter",
    namespace: null,
    dependencies: [],
    allowed_hosts: [],
    capabilities: { declared: [], required_by_imports: [], undeclared: [] },
    ...overrides,
  };
}

const UNRESTRICTED = {
  name: "network:request:unrestricted",
  risk: "high",
  description: "Reach any host",
};

/** What `POST /admin/plugins/preview` answers for one version. */
function previewOf(
  version: string,
  declared: Record<string, unknown>[] = [],
  registry: Record<string, unknown> | null = null,
) {
  return {
    id: "lua",
    name: "Lua",
    version,
    description: null,
    icon_url: null,
    banner_url: null,
    auth_type: "none",
    required_secrets: [],
    manifest_url: "https://registry.example/manifest",
    wasm_url: "https://registry.example/wasm",
    plugin_type: "interpreter",
    namespace: null,
    dependencies: [],
    allowed_hosts: [],
    capabilities: { declared, required_by_imports: [], undeclared: [] },
    lexicons: [],
    sha256: "a".repeat(64),
    ...(registry ? { registry } : {}),
  };
}

async function serve(
  page: Page,
  installed: Record<string, unknown>,
  catalogue: Record<string, unknown>[],
) {
  await page.route(/\/admin\/plugins(\?.*)?$/, (route) =>
    route.request().method() === "GET"
      ? route.fulfill({
          json: { plugins: [installed], encryption_configured: true },
        })
      : route.continue(),
  );
  await page.route("**/admin/plugins/official", (route) =>
    route.fulfill({ json: { plugins: catalogue, last_refreshed_at: null } }),
  );
}

const PLUGIN = "/dashboard/plugins/lua";

async function moreAction(page: Page, name: string) {
  await page.getByRole("button", { name: "More" }).click();
  await page.getByRole("menuitem", { name, exact: true }).click();
}

async function moreActions(page: Page): Promise<string[]> {
  await page.getByRole("button", { name: "More" }).click();
  const items = await page.getByRole("menuitem").allTextContents();
  await page.keyboard.press("Escape");
  return items.map((t) => t.trim());
}

/**
 * A registry install updates along the channel it follows, and the server
 * resolves that version. The listing here holds a stranger's `lua`, as a
 * stale or unchecked listing can, and the preview still names the
 * installed project. The new version adds a permission, which the operator
 * agrees to before the update, and the reload names it so the server grants
 * nothing the dialog didn't show.
 */
test("the update dialog moves a registry install along its channel", async ({ page }) => {
  const installed = registryInstall();
  await serve(page, installed, [
    {
      id: "lua",
      publisher_did: "did:plc:stranger",
      name: "Lua",
      description: null,
      icon_url: null,
      plugin_type: "interpreter",
      latest_version: "9.0.0",
      channels: {},
      lifecycle_state: "active",
      official: false,
      banner_url: null,
      releases: [],
      sections: {},
    },
  ]);
  const previewed: unknown[] = [];
  await page.route("**/admin/plugins/preview", (route) => {
    previewed.push(route.request().postDataJSON());
    return route.fulfill({ json: previewOf("1.1.0", [UNRESTRICTED]) });
  });
  const reloaded: unknown[] = [];
  await page.route("**/admin/plugins/lua/reload", (route) => {
    reloaded.push(route.request().postDataJSON());
    return route.fulfill({ json: { ...installed, version: "1.1.0" } });
  });

  await page.goto(PLUGIN);
  await expect(page.getByText("1.1.0 is out on the latest channel.")).toBeVisible();
  await page.getByRole("button", { name: "Update to 1.1.0" }).click();
  const dialog = page.getByRole("dialog", { name: "Update Lua to 1.1.0?" });
  await expect(dialog).toContainText("1.0.0 → 1.1.0 on the latest channel.");
  await expect(dialog.getByRole("region", { name: "New permissions" })).toContainText(UNRESTRICTED.name);

  // Nothing is reloaded until the new permission is allowed.
  await dialog.getByRole("button", { name: "Update", exact: true }).click();
  await expect(dialog.locator("[data-slot=error]")).toHaveText("Allow its changes to update.");
  expect(reloaded).toEqual([]);

  await dialog.getByRole("checkbox", { name: "Allow these permissions" }).check();
  await dialog.getByRole("button", { name: "Update", exact: true }).click();
  await expect
    .poll(() => reloaded)
    .toEqual([
      {
        registry: { expected_version: "1.1.0" },
        accepted_capabilities: [UNRESTRICTED.name],
        accepted_collections: {},
        accepted_lexicons: [],
        accepted_hosts: [],
      },
    ]);
  expect(JSON.stringify(previewed)).not.toContain("did:plc:stranger");
  expect(previewed).toContainEqual({ registry: { did: OFFICIAL_DID, name: "lua", channel: "latest" } });
});

/**
 * The update names the version its preview showed. When the channel moved
 * in between, the server refuses with 409 and the dialog says so, leaving
 * the installed version as it was.
 */
test("an update refused because the channel moved says so", async ({ page }) => {
  await serve(page, registryInstall(), []);
  await page.route("**/admin/plugins/preview", (route) => route.fulfill({ json: previewOf("1.1.0") }));
  const reloaded: unknown[] = [];
  await page.route("**/admin/plugins/lua/reload", (route) => {
    reloaded.push(route.request().postDataJSON());
    return route.fulfill({
      status: 409,
      json: { error: "lua resolved to 1.2.0 where 1.1.0 was previewed; the channel moved, so preview it again" },
    });
  });

  await page.goto(PLUGIN);
  await page.getByRole("button", { name: "Update to 1.1.0" }).click();
  const dialog = page.getByRole("dialog", { name: "Update Lua to 1.1.0?" });
  await expect(dialog).toContainText("It asks for no new permissions.");
  await dialog.getByRole("button", { name: "Update", exact: true }).click();
  await expect(dialog.locator("[data-slot=error]")).toContainText("the channel moved");
  expect(reloaded).toEqual([
    {
      registry: { expected_version: "1.1.0" },
      accepted_capabilities: [],
      accepted_collections: {},
      accepted_lexicons: [],
      accepted_hosts: [],
    },
  ]);
});

/**
 * A retired version keeps running, so the plugin's page is where an operator
 * learns of it. A channel that moved somewhere uninstallable offers nothing,
 * and says so rather than looking current.
 */
test("a retired install is flagged and its stuck channel explained", async ({ page }) => {
  await serve(
    page,
    registryInstall({
      update_available: false,
      latest_version: "1.2.0",
      latest_version_installable: false,
      latest_state: "unavailable",
      pending_releases: [],
      registry: {
        did: OFFICIAL_DID,
        name: "lua",
        channel: "latest",
        version_uri: `at://${OFFICIAL_DID}/software.release.version/1.0.0`,
        installed_state: "retired",
        installed_reason: "Leaks file handles",
        channel_state: "unavailable",
        unresolved: false,
      },
    }),
    [],
  );

  await page.goto(PLUGIN);
  await expect(page.getByText("This version is retired by its publisher: Leaks file handles.")).toBeVisible();
  await expect(page.getByText("The latest channel points to a version that isn't available. Nothing is offered until it moves to one that can be installed.")).toBeVisible();
  await expect(page.getByRole("button", { name: /^Update to / })).toHaveCount(0);
});

/** Switching channel names the channel; the server resolves its version. */
test("switch channel reloads the plugin onto the chosen channel", async ({ page }) => {
  const installed = registryInstall({ update_available: false, latest_version: "1.0.0", pending_releases: [] });
  await serve(page, installed, [
    {
      id: "lua",
      publisher_did: OFFICIAL_DID,
      name: "Lua",
      description: null,
      icon_url: null,
      plugin_type: "interpreter",
      latest_version: "1.0.0",
      channels: {
        latest: { version: "1.0.0", state: "active", installable: true, availability: "available" },
        beta: { version: "1.1.0-beta.1", state: "active", installable: true, availability: "available" },
      },
      lifecycle_state: "active",
      official: true,
      banner_url: null,
      releases: [release("1.1.0-beta.1"), release("1.0.0")],
      sections: {},
    },
  ]);
  const previewed: unknown[] = [];
  await page.route("**/admin/plugins/preview", (route) => {
    const body = route.request().postDataJSON();
    previewed.push(body);
    return route.fulfill({ json: previewOf(body.registry.channel === "beta" ? "1.1.0-beta.1" : "1.0.0") });
  });
  const reloaded: unknown[] = [];
  await page.route("**/admin/plugins/lua/reload", (route) => {
    reloaded.push(route.request().postDataJSON());
    return route.fulfill({ json: { ...installed, version: "1.1.0-beta.1" } });
  });

  await page.goto(PLUGIN);
  await moreAction(page, "Switch channel");
  const dialog = page.getByRole("dialog", { name: "Switch Lua's channel" });
  await dialog.getByRole("button", { name: /^Channel/ }).click();
  await page.getByRole("menuitemradio", { name: "beta (1.1.0-beta.1)" }).click();
  await expect(dialog).toContainText("It asks for no new permissions.");
  await dialog.getByRole("button", { name: "Switch channel" }).click();
  await expect
    .poll(() => reloaded)
    .toEqual([
      {
        registry: { channel: "beta", expected_version: "1.1.0-beta.1" },
        accepted_capabilities: [],
        accepted_collections: {},
        accepted_lexicons: [],
        accepted_hosts: [],
      },
    ]);
  expect(previewed).toContainEqual({ registry: { did: OFFICIAL_DID, name: "lua", channel: "beta" } });
});

function listing(latest: string) {
  return {
    id: "lua",
    publisher_did: OFFICIAL_DID,
    name: "Lua",
    description: null,
    icon_url: null,
    plugin_type: "interpreter",
    latest_version: latest,
    channels: {
      latest: {
        version: latest,
        state: "active",
        installable: true,
        availability: "available",
      },
    },
    lifecycle_state: "active",
    official: true,
    banner_url: null,
    releases: [release(latest)],
    sections: {},
  };
}

/**
 * A URL install follows no registry project, so it is offered no update,
 * even while the catalogue lists a newer version under its id and even if
 * the server's answer still said one was available. One no project matched
 * says why.
 */
for (const [label, registry] of [
  ["with no registry project", null],
  [
    "whose project is unresolved",
    {
      did: null,
      name: null,
      channel: null,
      version_uri: null,
      installed_state: null,
      installed_reason: null,
      channel_state: null,
      unresolved: true,
    },
  ],
] as const) {
  test(`a URL install ${label} is offered no update`, async ({ page }) => {
    await serve(page, registryInstall({ url: "https://example.com/lua/1.0.0/manifest.json", registry }), [listing("1.1.0")]);
    const previewed: unknown[] = [];
    await page.route("**/admin/plugins/preview", (route) => {
      previewed.push(route.request().postDataJSON());
      return route.fulfill({ json: previewOf("1.1.0") });
    });

    await page.goto(PLUGIN);
    await expect(page.getByRole("heading", { name: "Lua", level: 1 })).toBeVisible();
    await expect(page.getByRole("button", { name: /^Update to / })).toHaveCount(0);
    const items = await moreActions(page);
    expect(items).toContain("Reload");
    expect(items).not.toContain("Switch channel");
    if (registry) await expect(page.getByText("Installed from a URL the registry doesn't know, so it isn't offered updates.")).toBeVisible();
    expect(previewed).toEqual([]);
  });
}

/**
 * A catalogue plugin installs by its registry project and the chosen
 * channel, never from the listing's manifest URL.
 */
test("the catalogue installs by project and channel", async ({ page }) => {
  await page.route("**/admin/plugins/official", (route) => route.fulfill({ json: { plugins: [listing("1.0.0")], last_refreshed_at: null } }));
  await page.route("**/admin/plugins/preview", (route) =>
    route.fulfill({
      json: previewOf("1.0.0", [], {
        did: OFFICIAL_DID,
        name: "lua",
        channel: "latest",
        version: "1.0.0",
        version_uri: `at://${OFFICIAL_DID}/software.release.version/1.0.0`,
        state: "active",
      }),
    }),
  );
  const added: unknown[] = [];
  await page.route(/\/admin\/plugins(\?.*)?$/, (route) => {
    if (route.request().method() === "POST") {
      added.push(route.request().postDataJSON());
      return route.fulfill({ json: registryInstall() });
    }
    return route.fulfill({ json: { plugins: [], encryption_configured: true } });
  });

  await page.goto(`/dashboard/plugins/add/${OFFICIAL_DID}/lua`);
  await expect(fact(page.locator("main"), "Channels")).toContainText("latest: 1.0.0");
  await page.getByRole("button", { name: "Install", exact: true }).click();
  const sheet = page.getByRole("dialog", { name: "Install Lua" });
  await expect(sheet).toBeVisible();
  await sheet.getByRole("button", { name: "Install Lua" }).click();
  await expect
    .poll(() => added)
    .toEqual([
      {
        registry: { did: OFFICIAL_DID, name: "lua", channel: "latest", expected_version: "1.0.0" },
        accepted_capabilities: [],
        accepted_collections: {},
        accepted_lexicons: [],
        accepted_hosts: [],
      },
    ]);
});

/**
 * A plugin that's installed but not loaded is flagged in the list, and its
 * page says why and offers a reload, which accepts what it was last
 * accepted with.
 */
test("an unloaded plugin says why and reloads", async ({ page }) => {
  const installed = registryInstall({ loaded: false, update_available: false, beyond_consent: ["wasi:random"] });
  await serve(page, installed, []);
  const reloaded: unknown[] = [];
  await page.route("**/admin/plugins/lua/reload", (route) => {
    reloaded.push(route.request().postDataJSON());
    return route.fulfill({ json: { ...installed, loaded: true } });
  });

  await page.goto("/dashboard/plugins");
  await expect(page.getByText("Not loaded", { exact: true })).toBeVisible();

  await page.goto(PLUGIN);
  await expect(page.getByText("Not loaded. It needs wasi:random to start, which you haven't accepted.")).toBeVisible();
  expect(await moreActions(page)).not.toContain("Switch channel");
  await page.getByRole("button", { name: "Review and reload" }).click();
  await expect
    .poll(() => reloaded)
    .toEqual([
      {
        accepted_capabilities: [],
        accepted_collections: {},
        accepted_lexicons: [],
        accepted_hosts: [],
      },
    ]);
});
