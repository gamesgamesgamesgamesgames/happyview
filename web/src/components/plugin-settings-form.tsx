"use client";

import type { PluginSettingDefinition } from "@/lib/api";
import type { SettingDraft } from "@/lib/plugin-settings";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { MultiInput } from "@/components/ui/multi-input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";

// The enum select's "not set" item; Radix gives an empty value no item.
const UNSET = "__default__";

function placeholderFor(
  definition: PluginSettingDefinition,
): string | undefined {
  if (definition.type === "string" || definition.type === "number") {
    return definition.default != null ? String(definition.default) : undefined;
  }
  return undefined;
}

export function PluginSettingsForm({
  definitions,
  draft,
  onChange,
  disabled = false,
}: {
  definitions: PluginSettingDefinition[];
  draft: Record<string, SettingDraft>;
  onChange: (key: string, value: SettingDraft) => void;
  disabled?: boolean;
}) {
  return (
    <>
      {definitions.map((definition) => {
        const id = `setting-${definition.key}`;
        const value = draft[definition.key];
        return (
          <div key={definition.key} className="flex flex-col gap-2">
            {definition.type === "bool" ? (
              <div className="flex items-center gap-2">
                <Switch
                  id={id}
                  checked={value === true}
                  onCheckedChange={(checked) =>
                    onChange(definition.key, checked)
                  }
                  disabled={disabled}
                />
                <Label htmlFor={id}>{definition.name}</Label>
              </div>
            ) : (
              <Label htmlFor={id}>{definition.name}</Label>
            )}
            {definition.type === "string" ? (
              <Input
                id={id}
                value={typeof value === "string" ? value : ""}
                placeholder={placeholderFor(definition)}
                onChange={(e) => onChange(definition.key, e.target.value)}
                disabled={disabled}
              />
            ) : null}
            {definition.type === "number" ? (
              <Input
                id={id}
                inputMode="decimal"
                value={typeof value === "string" ? value : ""}
                placeholder={placeholderFor(definition)}
                onChange={(e) => onChange(definition.key, e.target.value)}
                disabled={disabled}
              />
            ) : null}
            {definition.type === "list" ? (
              <MultiInput
                id={id}
                values={Array.isArray(value) ? value : [""]}
                onChange={(rows) => onChange(definition.key, rows)}
                disabled={disabled}
              />
            ) : null}
            {definition.type === "enum" ? (
              <Select
                value={typeof value === "string" && value ? value : UNSET}
                onValueChange={(next) =>
                  onChange(definition.key, next === UNSET ? "" : next)
                }
                disabled={disabled}
              >
                <SelectTrigger id={id} className="w-56">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={UNSET}>
                    {definition.default
                      ? `Default (${definition.default})`
                      : "Not set"}
                  </SelectItem>
                  {definition.options.map((option) => (
                    <SelectItem key={option} value={option}>
                      {option}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            ) : null}
            {definition.description ? (
              <p className="text-xs text-muted-foreground">
                {definition.description}
              </p>
            ) : null}
          </div>
        );
      })}
    </>
  );
}
