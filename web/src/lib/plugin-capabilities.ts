import type { CapabilityEntry, CapabilityReport } from "@/types/plugins";

// A plugin is granted exactly what it declared, and that is what the
// consent dialog and the installed-plugins table show. One helper keeps
// that rule in one place.
export function visibleCapabilities(
  report: CapabilityReport,
): CapabilityEntry[] {
  return report.declared;
}

/** What `next` declares that `installed` doesn't. */
export function newCapabilities(
  installed: CapabilityReport,
  next: CapabilityReport,
): CapabilityEntry[] {
  const held = new Set(visibleCapabilities(installed).map((c) => c.name));
  return visibleCapabilities(next).filter((c) => !held.has(c.name));
}
