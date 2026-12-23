import type { PluginSettingDefinition } from "./api";

/**
 * What the form holds for each setting while it's edited: text for a string
 * or number, a flag, rows for a list, an option for an enum. An empty string
 * means "not set", which reads the setting's default.
 */
export type SettingDraft = string | boolean | string[];

/** The draft for each setting, from what the operator stored. */
export function draftFromStored(
  definitions: PluginSettingDefinition[],
  stored: Record<string, unknown>,
): Record<string, SettingDraft> {
  const draft: Record<string, SettingDraft> = {};
  for (const definition of definitions) {
    const value = stored[definition.key];
    switch (definition.type) {
      case "bool":
        draft[definition.key] =
          typeof value === "boolean" ? value : (definition.default ?? false);
        break;
      case "list":
        draft[definition.key] = [
          ...(Array.isArray(value) ? value.map(String) : []),
          "",
        ];
        break;
      case "number":
        draft[definition.key] = typeof value === "number" ? String(value) : "";
        break;
      default:
        draft[definition.key] = typeof value === "string" ? value : "";
    }
  }
  return draft;
}

/**
 * The values to store. A setting left empty, or a flag or list equal to its
 * default, is sent as null, so it keeps reading the default if a plugin
 * update changes it; a number that doesn't parse is sent as typed, for the server to
 * name in its refusal.
 */
export function valuesFromDraft(
  definitions: PluginSettingDefinition[],
  draft: Record<string, SettingDraft>,
): Record<string, unknown> {
  const values: Record<string, unknown> = {};
  for (const definition of definitions) {
    const value = draft[definition.key];
    switch (definition.type) {
      case "bool": {
        const flag = value === true;
        values[definition.key] =
          flag === (definition.default ?? false) ? null : flag;
        break;
      }
      case "list": {
        const items = Array.isArray(value)
          ? value.map((item) => item.trim()).filter(Boolean)
          : [];
        const fallback = definition.default ?? [];
        values[definition.key] =
          items.length === fallback.length &&
          items.every((item, i) => item === fallback[i])
            ? null
            : items;
        break;
      }
      case "number": {
        const text = typeof value === "string" ? value.trim() : "";
        const parsed = Number(text);
        values[definition.key] =
          text === "" ? null : Number.isFinite(parsed) ? parsed : text;
        break;
      }
      default:
        values[definition.key] =
          typeof value === "string" && value !== "" ? value : null;
    }
  }
  return values;
}
