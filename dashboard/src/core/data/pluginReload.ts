import { AdminApiError, type AdminApi } from "./api";
import { capabilitiesByRisk, hostChange, newCapabilities, type Capability, type CapabilityReport, type HostChange, type InstalledPlugin, type PluginPreview } from "./plugins";

/** HappyView's refusal of a reload that doesn't accept every capability the reloaded plugin declares. */
const CONSENT_MISSING = "capability consent missing";

export type ReloadOutcome =
  | { kind: "reloaded"; plugin: InstalledPlugin }
  | { kind: "consent"; preview: PluginPreview; added: Capability[]; hosts: HostChange | null };

type ReloadApi = Pick<AdminApi, "reloadPlugin" | "previewPlugin">;

const names = (report: CapabilityReport): string[] => capabilitiesByRisk(report).map((c) => c.name);

export const isConsentRefusal = (cause: unknown): boolean =>
  cause instanceof AdminApiError && cause.status === 400 && cause.message.startsWith(CONSENT_MISSING);

/**
 * Reload a plugin. A registry install fetches the same release again, so
 * what it holds covers it. A URL install fetches its manifest again, which
 * may now ask for more or reach other hosts: it's previewed first, and any
 * change comes back for the operator to consent to.
 */
export async function reloadInstalled(api: ReloadApi, plugin: InstalledPlugin): Promise<ReloadOutcome> {
  if (!plugin.url) return { kind: "reloaded", plugin: await api.reloadPlugin(plugin.id, { acceptedCapabilities: names(plugin.capabilities) }) };
  const preview = await api.previewPlugin({ url: plugin.url });
  const added = newCapabilities(plugin.capabilities, preview.capabilities);
  const hosts = hostChange(plugin, preview);
  if (added.length || hosts) return { kind: "consent", preview, added, hosts };
  return { kind: "reloaded", plugin: await reloadPreviewed(api, plugin.id, preview) };
}

/**
 * Reload once the operator has consented to `preview`. Everything it declares
 * is named, so a manifest that changed again since is refused rather than
 * granted more than was shown.
 */
export async function reloadPreviewed(api: ReloadApi, id: string, preview: PluginPreview): Promise<InstalledPlugin> {
  try {
    return await api.reloadPlugin(id, { acceptedCapabilities: names(preview.capabilities) });
  } catch (cause) {
    if (isConsentRefusal(cause)) throw new Error("Its manifest changed again since it was read. Reload again to see what it asks for now.");
    throw cause;
  }
}
