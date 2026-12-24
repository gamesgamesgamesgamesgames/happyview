import {
  ApiError,
  previewPlugin,
  reloadPlugin,
  type PluginPreview,
} from "./api";
import {
  acceptance,
  newCapabilities,
  newLexicons,
} from "./plugin-capabilities";
import type {
  CapabilityEntry,
  PluginSummary,
  ShippedLexicon,
} from "@/types/plugins";

/** The prefix of the server's refusal when a reload would be granted
 * something the request didn't accept. */
const CONSENT_MISSING = "capability consent missing";

export type ReloadOutcome =
  | { kind: "reloaded"; plugin: PluginSummary }
  | {
      kind: "consent";
      preview: PluginPreview;
      added: CapabilityEntry[];
      addedLexicons: ShippedLexicon[];
    };

function isConsentRefusal(e: unknown): boolean {
  return (
    e instanceof ApiError &&
    e.status === 400 &&
    e.message.startsWith(CONSENT_MISSING)
  );
}

/**
 * Reload a plugin from its source, accepting what it already holds.
 *
 * The server refuses a reload that doesn't accept everything the reloaded
 * version declares, reaches and ships. A registry install fetches the same
 * release again, so what it holds covers it. A URL install fetches its
 * manifest again, which may now ask for more: then the manifest is
 * previewed and what it adds comes back for the operator to consent to,
 * rather than being accepted on their behalf.
 */
export async function reloadInstalledPlugin(
  plugin: PluginSummary,
): Promise<ReloadOutcome> {
  try {
    const reloaded = await reloadPlugin(
      plugin.id,
      acceptance(plugin.capabilities, plugin.shipped_lexicons),
    );
    return { kind: "reloaded", plugin: reloaded };
  } catch (e) {
    if (!isConsentRefusal(e) || !plugin.url) throw e;
    const preview = await previewPlugin({ url: plugin.url });
    const added = newCapabilities(plugin.capabilities, preview.capabilities);
    const addedLexicons = newLexicons(
      plugin.shipped_lexicons,
      preview.lexicons,
    );
    // The manifest moved back between the two reads: nothing new to ask.
    if (added.length === 0 && addedLexicons.length === 0) {
      return {
        kind: "reloaded",
        plugin: await reloadPreviewed(plugin.id, preview),
      };
    }
    return { kind: "consent", preview, added, addedLexicons };
  }
}

/**
 * Reload once the operator has consented to what `preview` shows.
 * Everything it declares and ships is named, so a manifest that changed
 * again since the preview is refused rather than granted more than was shown.
 */
export function reloadPreviewed(
  id: string,
  preview: PluginPreview,
): Promise<PluginSummary> {
  return reloadPlugin(id, {
    ...acceptance(preview.capabilities, preview.lexicons),
    preview_digest: preview.preview_digest,
  });
}
