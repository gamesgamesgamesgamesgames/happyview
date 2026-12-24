import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  ApiError,
  previewPlugin,
  reloadPlugin,
  type PluginPreview,
} from "./api";
import { reloadInstalledPlugin, reloadPreviewed } from "./plugin-reload";
import type {
  CapabilityEntry,
  CapabilityReport,
  PluginSummary,
  ShippedLexicon,
} from "@/types/plugins";

vi.mock("./api", () => ({
  ApiError: class ApiError extends Error {
    status: number;
    constructor(status: number, message: string) {
      super(message);
      this.status = status;
    }
  },
  previewPlugin: vi.fn(),
  reloadPlugin: vi.fn(),
}));

const reload = vi.mocked(reloadPlugin);
const preview = vi.mocked(previewPlugin);

function cap(name: string): CapabilityEntry {
  return { name, risk: "medium", description: name } as CapabilityEntry;
}

function report(...names: string[]): CapabilityReport {
  return { declared: names.map(cap) } as unknown as CapabilityReport;
}

function lexicon(id: string): ShippedLexicon {
  return {
    id,
    lexicon_type: "record",
    status: "adds",
    indexes: true,
    backfills: true,
  };
}

function installed(
  capabilities: CapabilityReport,
  url: string | null = "https://example.com/plugin/manifest.json",
  shipped_lexicons: ShippedLexicon[] = [],
): PluginSummary {
  return {
    id: "steam",
    url,
    capabilities,
    shipped_lexicons,
  } as unknown as PluginSummary;
}

function manifest(
  capabilities: CapabilityReport,
  lexicons: ShippedLexicon[] = [],
): PluginPreview {
  return {
    id: "steam",
    capabilities,
    lexicons,
    allowed_hosts: [],
    preview_digest: "previewed",
  } as unknown as PluginPreview;
}

function accepting(names: string[], lexicons: string[] = []) {
  return {
    accepted_capabilities: names,
    accepted_collections: {},
    accepted_lexicons: lexicons,
    accepted_hosts: [],
  };
}

const refused = new ApiError(400, "capability consent missing: database:write");

beforeEach(() => {
  vi.resetAllMocks();
});

describe("reloadInstalledPlugin", () => {
  it("accepts the capabilities the plugin already holds", async () => {
    const plugin = installed(report("network:request", "kv:read"));
    reload.mockResolvedValue(plugin);

    expect(await reloadInstalledPlugin(plugin)).toEqual({
      kind: "reloaded",
      plugin,
    });
    expect(reload).toHaveBeenCalledWith(
      "steam",
      accepting(["network:request", "kv:read"]),
    );
    expect(preview).not.toHaveBeenCalled();
  });

  it("asks for consent to what a changed manifest adds", async () => {
    const plugin = installed(report("kv:read"));
    const next = manifest(report("kv:read", "database:write"));
    reload.mockRejectedValue(refused);
    preview.mockResolvedValue(next);

    const outcome = await reloadInstalledPlugin(plugin);

    expect(outcome).toEqual({
      kind: "consent",
      preview: next,
      added: [cap("database:write")],
      addedLexicons: [],
    });
    expect(preview).toHaveBeenCalledWith({ url: plugin.url });
    // Nothing is reloaded until the operator consents.
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("reloads without asking when the manifest adds nothing by the time it is read", async () => {
    const plugin = installed(report("kv:read"));
    const reloaded = installed(report("kv:read"));
    reload.mockRejectedValueOnce(refused).mockResolvedValueOnce(reloaded);
    preview.mockResolvedValue(manifest(report("kv:read")));

    expect(await reloadInstalledPlugin(plugin)).toEqual({
      kind: "reloaded",
      plugin: reloaded,
    });
    expect(reload).toHaveBeenLastCalledWith("steam", {
      ...accepting(["kv:read"]),
      preview_digest: "previewed",
    });
  });

  it("asks again when a capability it holds reaches a new collection", async () => {
    const named = (collections: string[]) =>
      ({
        declared: [{ ...cap("record_scripts:named"), collections }],
      }) as unknown as CapabilityReport;
    const plugin = installed(named(["com.x.a"]));
    const next = manifest(named(["com.x.a", "app.bsky.feed.post"]));
    reload.mockRejectedValue(refused);
    preview.mockResolvedValue(next);

    expect(await reloadInstalledPlugin(plugin)).toEqual({
      kind: "consent",
      preview: next,
      added: [
        { ...cap("record_scripts:named"), collections: ["app.bsky.feed.post"] },
      ],
      addedLexicons: [],
    });
    expect(reload).toHaveBeenCalledWith("steam", {
      accepted_capabilities: ["record_scripts:named"],
      accepted_collections: { "record_scripts:named": ["com.x.a"] },
      accepted_lexicons: [],
      accepted_hosts: [],
    });
  });

  it("asks again when network:request reaches a new host", async () => {
    const network = (hosts: string[]) =>
      ({
        declared: [{ ...cap("network:request"), hosts }],
      }) as unknown as CapabilityReport;
    const plugin = installed(network(["API.example.com"]));
    const next = manifest(network(["api.example.com", "elsewhere.example"]));
    reload.mockRejectedValue(refused);
    preview.mockResolvedValue(next);

    expect(await reloadInstalledPlugin(plugin)).toEqual({
      kind: "consent",
      preview: next,
      added: [{ ...cap("network:request"), hosts: ["elsewhere.example"] }],
      addedLexicons: [],
    });
    expect(reload).toHaveBeenCalledWith("steam", {
      accepted_capabilities: ["network:request"],
      accepted_collections: {},
      accepted_lexicons: [],
      accepted_hosts: ["API.example.com"],
    });
  });

  it("asks again when a manifest ships a new lexicon", async () => {
    const plugin = installed(report("kv:read"), undefined, [
      lexicon("com.x.a"),
    ]);
    const next = manifest(report("kv:read"), [
      lexicon("com.x.a"),
      lexicon("app.bsky.feed.post"),
    ]);
    reload.mockRejectedValue(refused);
    preview.mockResolvedValue(next);

    expect(await reloadInstalledPlugin(plugin)).toEqual({
      kind: "consent",
      preview: next,
      added: [],
      addedLexicons: [lexicon("app.bsky.feed.post")],
    });
    expect(reload).toHaveBeenCalledWith(
      "steam",
      accepting(["kv:read"], ["com.x.a"]),
    );
  });

  it("passes other refusals through", async () => {
    const plugin = installed(report("kv:read"));
    const other = new ApiError(400, "Failed to fetch manifest: 404");
    reload.mockRejectedValue(other);

    await expect(reloadInstalledPlugin(plugin)).rejects.toBe(other);
    expect(preview).not.toHaveBeenCalled();
  });
});

describe("reloadPreviewed", () => {
  it("names everything the previewed manifest declares, and the preview", async () => {
    reload.mockResolvedValue(installed(report()));

    await reloadPreviewed(
      "steam",
      manifest(report("kv:read", "database:write"), [lexicon("com.x.a")]),
    );

    expect(reload).toHaveBeenCalledWith("steam", {
      ...accepting(["kv:read", "database:write"], ["com.x.a"]),
      preview_digest: "previewed",
    });
  });
});
