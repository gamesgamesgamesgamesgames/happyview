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

function installed(
  capabilities: CapabilityReport,
  url: string | null = "https://example.com/plugin/manifest.json",
): PluginSummary {
  return { id: "steam", url, capabilities } as unknown as PluginSummary;
}

function manifest(capabilities: CapabilityReport): PluginPreview {
  return {
    id: "steam",
    capabilities,
    allowed_hosts: [],
  } as unknown as PluginPreview;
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
    expect(reload).toHaveBeenCalledWith("steam", {
      accepted_capabilities: ["network:request", "kv:read"],
    });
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
      accepted_capabilities: ["kv:read"],
    });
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
  it("names everything the previewed manifest declares", async () => {
    reload.mockResolvedValue(installed(report()));

    await reloadPreviewed(
      "steam",
      manifest(report("kv:read", "database:write")),
    );

    expect(reload).toHaveBeenCalledWith("steam", {
      accepted_capabilities: ["kv:read", "database:write"],
    });
  });
});
