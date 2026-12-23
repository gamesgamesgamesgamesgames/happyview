"use client";

import { useEffect, useState } from "react";
import { Loader2 } from "lucide-react";

import {
  ResponsiveDialog,
  ResponsiveDialogContent,
  ResponsiveDialogDescription,
  ResponsiveDialogFooter,
  ResponsiveDialogHeader,
  ResponsiveDialogTitle,
} from "@/components/ui/responsive-dialog";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import {
  releaseDroppedLexicons,
  removePlugin,
  type LexiconDisposal,
} from "@/lib/api";
import { defaultDisposals, everyChosen } from "@/lib/lexicon-disposal";
import type { PluginSummary } from "@/types/plugins";

interface PluginDialogProps {
  plugin: PluginSummary | null;
  open: boolean;
  /** Whether the operator may keep a lexicon, which needs `lexicons:create`. */
  canKeep: boolean;
  onClose: () => void;
  onDone: () => void;
}

/** Asks what becomes of each lexicon a plugin installed before removing it. */
export function PluginRemoveDialog({
  plugin,
  open,
  canKeep,
  onClose,
  onDone,
}: PluginDialogProps) {
  if (!plugin) return null;
  return (
    <LexiconChoicesDialog
      open={open}
      lexicons={[...plugin.lexicons, ...plugin.dropped_lexicons]}
      title={`Remove ${plugin.name}`}
      description={`${plugin.name} installed these lexicons. Keep each one as your own, or remove it along with the records indexed under it.`}
      confirm="Remove plugin"
      destructive
      canKeep={canKeep}
      onConfirm={(choices) => removePlugin(plugin.id, choices)}
      onClose={onClose}
      onDone={onDone}
    />
  );
}

/** Asks what becomes of each lexicon a plugin stopped shipping. */
export function PluginDroppedLexiconsDialog({
  plugin,
  open,
  canKeep,
  onClose,
  onDone,
}: PluginDialogProps) {
  if (!plugin) return null;
  return (
    <LexiconChoicesDialog
      open={open}
      lexicons={plugin.dropped_lexicons}
      title="Lexicons this version no longer ships"
      description={`Keep each one as your own, or remove it along with the records indexed under it. Until you choose, it stays in use and ${plugin.name} still holds it.`}
      confirm="Save"
      canKeep={canKeep}
      onConfirm={(choices) => releaseDroppedLexicons(plugin.id, choices)}
      onClose={onClose}
      onDone={onDone}
    />
  );
}

function LexiconChoicesDialog({
  open,
  lexicons,
  title,
  description,
  confirm,
  destructive,
  canKeep,
  onConfirm,
  onClose,
  onDone,
}: {
  open: boolean;
  lexicons: string[];
  title: string;
  description: string;
  confirm: string;
  destructive?: boolean;
  canKeep: boolean;
  onConfirm: (choices: Record<string, LexiconDisposal>) => Promise<unknown>;
  onClose: () => void;
  onDone: () => void;
}) {
  const [choices, setChoices] = useState<
    Partial<Record<string, LexiconDisposal>>
  >({});
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ids = lexicons.join(",");

  useEffect(() => {
    if (!open) return;
    setChoices(defaultDisposals(ids.split(",").filter(Boolean), canKeep));
    setError(null);
  }, [open, ids, canKeep]);

  if (!open) return null;

  const chosen = everyChosen(lexicons, choices);

  const handleConfirm = async () => {
    if (!everyChosen(lexicons, choices)) return;
    setSaving(true);
    setError(null);
    try {
      await onConfirm(choices);
      onDone();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <ResponsiveDialog
      open
      onOpenChange={(next) => {
        if (!next && !saving) onClose();
      }}
    >
      <ResponsiveDialogContent>
        <ResponsiveDialogHeader>
          <ResponsiveDialogTitle>{title}</ResponsiveDialogTitle>
          <ResponsiveDialogDescription>
            {description}
          </ResponsiveDialogDescription>
        </ResponsiveDialogHeader>

        <div className="flex flex-col gap-4 px-4 md:px-0">
          {lexicons.map((id) => (
            <div key={id} className="flex flex-col gap-2">
              <code className="text-sm">{id}</code>
              <RadioGroup
                className="flex gap-6"
                value={choices[id] ?? ""}
                disabled={saving}
                onValueChange={(value) =>
                  setChoices((current) => ({
                    ...current,
                    [id]: value as LexiconDisposal,
                  }))
                }
              >
                <div className="flex items-center gap-2">
                  <RadioGroupItem
                    value="keep"
                    id={`keep-${id}`}
                    disabled={!canKeep}
                  />
                  <Label htmlFor={`keep-${id}`}>Keep</Label>
                </div>
                <div className="flex items-center gap-2">
                  <RadioGroupItem value="remove" id={`remove-${id}`} />
                  <Label htmlFor={`remove-${id}`}>Remove</Label>
                </div>
              </RadioGroup>
            </div>
          ))}
          {canKeep ? null : (
            <p className="text-sm text-muted-foreground">
              Keeping a lexicon needs the lexicons:create permission.
            </p>
          )}
          {error ? (
            <p
              role="alert"
              className="rounded-lg border border-destructive/50 bg-destructive/10 p-3 text-sm text-destructive"
            >
              {error}
            </p>
          ) : null}
        </div>

        <ResponsiveDialogFooter>
          <Button variant="outline" onClick={onClose} disabled={saving}>
            Cancel
          </Button>
          <Button
            variant={destructive ? "destructive" : "default"}
            onClick={handleConfirm}
            disabled={saving || !chosen}
          >
            {saving && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
            {confirm}
          </Button>
        </ResponsiveDialogFooter>
      </ResponsiveDialogContent>
    </ResponsiveDialog>
  );
}
