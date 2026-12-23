import type { EventPurgeFilter } from "../../data/types";
import { eventQuery, NO_EVENT_FILTERS, rangeProblem } from "../logs/eventQuery";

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

/** Why a subject can't be purged by, or null. Blank is any subject; otherwise an exact DID or AT URI: HappyView matches it inside longer subjects, and treats % and _ as patterns. */
export function purgeSubjectProblem(subject: string): string | null {
  const value = subject.trim();
  if (!value) return null;
  if (/[%_]/.test(value)) return "Needs to be an exact DID or AT URI, without % or _.";
  return EXACT_DID.test(value) || EXACT_AT_URI.test(value) ? null : "Needs to be a full DID or AT URI.";
}

/** Whether a longer subject could also contain this one, so the purge takes it too. */
export const reachesLonger = (subject: string): boolean => !BARE_DID_PLC.test(subject.trim());

export const matchesText = (count: number): string =>
  count === 0 ? "No entries match." : `${count.toLocaleString("en-US")} ${count === 1 ? "entry matches" : "entries match"}.`;

/** The purge form as typed. Dates are whole local days, the end included, as the event log's filters are. */
export type PurgeForm = { subject: string; type: string; severity: string[]; category: string[]; from: string; to: string };

export const NO_PURGE_FORM: PurgeForm = { subject: "", type: "", severity: [], category: [], from: "", to: "" };

export function purgeProblem(form: PurgeForm): string | null {
  return purgeSubjectProblem(form.subject) ?? rangeProblem({ ...NO_EVENT_FILTERS, when: "custom", from: form.from, to: form.to }) ?? null;
}

export function purgeFilter(form: PurgeForm): EventPurgeFilter {
  const query = eventQuery({ q: form.subject, severity: form.severity, category: form.category, when: "custom", from: form.from, to: form.to }, 0);
  const type = form.type.trim();
  return { ...query, ...(type && { eventType: type }) };
}

/** What a purge with `form` takes, a line per filter set; none is every entry. */
export function purgeScope(form: PurgeForm): string[] {
  const subject = form.subject.trim();
  const type = form.type.trim();
  return [
    subject && `Subject contains ${subject}`,
    type && `Type is ${type}`,
    form.severity.length > 0 && `Severity is ${form.severity.join(" or ")}`,
    form.category.length > 0 && `Category is ${form.category.join(" or ")}`,
    form.from && `On or after ${form.from}`,
    form.to && `On or before ${form.to}`,
  ].filter((line): line is string => Boolean(line));
}
