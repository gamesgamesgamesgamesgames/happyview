import type { Acceptance } from "@/lib/api";
import type {
  CapabilityEntry,
  CapabilityReport,
  ShippedLexicon,
} from "@/types/plugins";

// A plugin is granted exactly what it declared, and that is what the
// consent dialog and the installed-plugins table show. One helper keeps
// that rule in one place.
export function visibleCapabilities(
  report: CapabilityReport,
): CapabilityEntry[] {
  return report.declared;
}

/**
 * What `next` declares that `installed` doesn't: a capability it lacks, or
 * one it holds that now reaches more collections, carrying only those.
 */
export function newCapabilities(
  installed: CapabilityReport,
  next: CapabilityReport,
): CapabilityEntry[] {
  const held = new Map(
    visibleCapabilities(installed).map((c) => [
      c.name,
      new Set(c.collections ?? []),
    ]),
  );
  return visibleCapabilities(next).flatMap((c) => {
    const collections = held.get(c.name);
    if (!collections) return [c];
    const added = (c.collections ?? []).filter((x) => !collections.has(x));
    return added.length > 0 ? [{ ...c, collections: added }] : [];
  });
}

/** What `next` ships that `installed` doesn't. */
export function newLexicons(
  installed: ShippedLexicon[],
  next: ShippedLexicon[],
): ShippedLexicon[] {
  const held = new Set(installed.map((l) => l.id));
  return next.filter((l) => !held.has(l.id));
}

/** A request accepting everything `report` declares and `lexicons` ships. */
export function acceptance(
  report: CapabilityReport,
  lexicons: ShippedLexicon[],
): Acceptance {
  const declared = visibleCapabilities(report);
  return {
    accepted_capabilities: declared.map((c) => c.name),
    accepted_collections: Object.fromEntries(
      declared
        .filter((c) => c.collections && c.collections.length > 0)
        .map((c) => [c.name, c.collections ?? []]),
    ),
    accepted_lexicons: lexicons.map((l) => l.id),
  };
}
