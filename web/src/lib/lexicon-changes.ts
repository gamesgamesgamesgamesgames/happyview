import type { LexiconChange } from "@/types/plugins";

const ADDITIONS: ReadonlySet<LexiconChange["kind"]> = new Set([
  "added_definition",
  "added_property",
  "added_union_ref",
  "added_known_value",
  "added_error",
]);

/** Whether every change only adds to the lexicon, so the plugin's copy
 * extends the one here. */
export function onlyAdds(changes: LexiconChange[] | undefined): boolean {
  return (
    !!changes &&
    changes.length > 0 &&
    changes.every((change) => ADDITIONS.has(change.kind))
  );
}

const WORDS: Record<LexiconChange["kind"], string> = {
  added_definition: "adds a definition",
  added_main_definition: "adds a main definition",
  removed_definition: "removes a definition",
  added_property: "adds an optional property",
  added_required_property: "adds a required property",
  removed_property: "removes a property",
  became_required: "makes it required",
  became_optional: "makes it optional",
  nullable_changed: "changes whether it can be null",
  type_changed: "changes its type",
  key_changed: "changes the record key",
  ref_changed: "points it at another definition",
  added_union_ref: "adds a type to the union",
  removed_union_ref: "removes a type from the union",
  closed_changed: "opens or closes the union",
  added_known_value: "adds a known value",
  removed_known_value: "removes a known value",
  enum_changed: "changes its allowed values",
  const_changed: "changes its fixed value",
  default_changed: "changes its default",
  constraint_changed: "changes a constraint",
  added_error: "adds an error",
  removed_error: "removes an error",
  added_body: "adds a body",
  removed_body: "removes a body",
  encoding_changed: "changes the encoding",
  changed: "changes it",
};

/** One change a plugin's copy of a lexicon makes, in words. */
export function changeText(change: LexiconChange): string {
  const what =
    change.kind === "type_changed"
      ? `changes its type from ${change.from} to ${change.to}`
      : change.kind === "constraint_changed"
        ? `changes ${change.name}`
        : change.kind === "changed" && change.name
          ? `changes ${change.name}`
          : WORDS[change.kind];
  return change.path ? `${change.path}: ${what}` : what;
}
