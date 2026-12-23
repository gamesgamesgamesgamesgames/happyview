/** A did:plc is always this long, so no other subject can contain it. */
const DID_PLC = "did:plc:[a-z2-7]{24}";
const DID_WEB = "did:web:[a-z0-9-]+(?:\\.[a-z0-9-]+)+(?::[A-Za-z0-9.-]+)*";
/** Other methods' identifiers are long; a short one is likely cut off. */
const DID_OTHER = "did:(?!plc:|web:)[a-z]+:[A-Za-z0-9.:-]{16,}";
const ANY_DID = `(?:${DID_PLC}|${DID_WEB}|${DID_OTHER})`;
const NSID = "[A-Za-z][A-Za-z0-9-]*(?:\\.[A-Za-z0-9-]+){2,}";
const RKEY = "[A-Za-z0-9.~:-]+";
const EXACT_DID = new RegExp(`^${ANY_DID}$`);
const EXACT_AT_URI = new RegExp(`^at://${ANY_DID}(?:/${NSID}(?:/${RKEY})?)?$`);
const BARE_DID_PLC = new RegExp(`^${DID_PLC}$`);

/** Why a subject can't be purged by, or null. The subject must be an exact DID or AT URI: HappyView matches it inside longer subjects, and treats % and _ as patterns. */
export function purgeSubjectProblem(subject: string): string | null {
  const value = subject.trim();
  if (!value) return "Enter a DID or an AT URI.";
  if (/[%_]/.test(value)) return "Needs to be an exact DID or AT URI, without % or _.";
  return EXACT_DID.test(value) || EXACT_AT_URI.test(value) ? null : "Needs to be a full DID or AT URI.";
}

/** Whether a longer subject could also contain this one, so the purge takes it too. */
export const reachesLonger = (subject: string): boolean => !BARE_DID_PLC.test(subject.trim());

export const matchesText = (count: number): string =>
  count === 0 ? "No entries match." : `${count.toLocaleString("en-US")} ${count === 1 ? "entry matches" : "entries match"}.`;
