import { AdminApiError, type AdminApi } from "./api";
import { acceptance, hostChange, newCapabilities, newLexicons, type Capability, type HostChange, type InstalledPlugin, type PluginPreview, type ShippedLexicon } from "./plugins";

/** HappyView's refusal of a reload that doesn't accept every capability the reloaded plugin declares. */
const CONSENT_MISSING = "capability consent missing";

/** HappyView's refusal of an install or reload whose plugin changed since the preview it names. */
const PREVIEW_CHANGED = "the plugin changed since it was previewed";

export type ReloadOutcome =
  | { kind: "reloaded"; plugin: InstalledPlugin }
  | { kind: "consent"; preview: PluginPreview; added: Capability[]; hosts: HostChange | null; lexicons: ShippedLexicon[] };

type ReloadApi = Pick<AdminApi, "reloadPlugin" | "previewPlugin">;

export const isConsentRefusal = (cause: unknown): boolean =>
  cause instanceof AdminApiError && cause.status === 400 && cause.message.startsWith(CONSENT_MISSING);

export const isPreviewChanged = (cause: unknown): boolean =>
  cause instanceof AdminApiError && cause.status === 409 && cause.message.startsWith(PREVIEW_CHANGED);

/**
 * Reload a plugin. A registry install fetches the same release again, so
 * what it holds covers it. A URL install fetches its manifest again, which
 * may now ask for more, reach other hosts, or ship other lexicons: it's previewed first, and any
 * change comes back for the operator to consent to.
 */
export async function reloadInstalled(api: ReloadApi, plugin: InstalledPlugin): Promise<ReloadOutcome> {
  if (!plugin.url) return { kind: "reloaded", plugin: await api.reloadPlugin(plugin.id, { accepted: acceptance(plugin.capabilities, plugin.shippedLexicons) }) };
  const preview = await api.previewPlugin({ url: plugin.url });
  const added = newCapabilities(plugin.capabilities, preview.capabilities);
  const hosts = hostChange(plugin, preview);
  const lexicons = newLexicons(plugin.shippedLexicons, preview.lexicons);
  if (added.length || hosts || lexicons.length) return { kind: "consent", preview, added, hosts, lexicons };
  return { kind: "reloaded", plugin: await reloadPreviewed(api, plugin.id, preview) };
}

/**
 * Reload once the operator has consented to `preview`. Everything it declares
 * is named, so a manifest that changed again since is refused rather than
 * granted more than was shown.
 */
export async function reloadPreviewed(api: ReloadApi, id: string, preview: PluginPreview): Promise<InstalledPlugin> {
  try {
    return await api.reloadPlugin(id, { accepted: acceptance(preview.capabilities, preview.lexicons), previewDigest: preview.previewDigest });
  } catch (cause) {
    if (isConsentRefusal(cause) || isPreviewChanged(cause)) throw new Error("Its manifest changed again since it was read. Reload again to see what it asks for now.");
    throw cause;
  }
}
