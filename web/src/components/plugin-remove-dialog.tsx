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
import { removePlugin, type LexiconDisposal } from "@/lib/api";
import type { PluginSummary } from "@/types/plugins";

interface PluginRemoveDialogProps {
  plugin: PluginSummary | null;
  open: boolean;
  onClose: () => void;
  onRemoved: () => void;
}

/** Asks what becomes of each lexicon a plugin installed before removing it. */
export function PluginRemoveDialog({
  plugin,
  open,
  onClose,
  onRemoved,
}: PluginRemoveDialogProps) {
  const [choices, setChoices] = useState<Record<string, LexiconDisposal>>({});
  const [removing, setRemoving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open || !plugin) return;
    setChoices(
      Object.fromEntries(plugin.lexicons.map((id) => [id, "keep" as const])),
    );
    setError(null);
  }, [open, plugin]);

  if (!plugin || !open) return null;

  const handleRemove = async () => {
    setRemoving(true);
    setError(null);
    try {
      await removePlugin(plugin.id, choices);
      onRemoved();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setRemoving(false);
    }
  };

  return (
    <ResponsiveDialog
      open
      onOpenChange={(next) => {
        if (!next && !removing) onClose();
      }}
    >
      <ResponsiveDialogContent>
        <ResponsiveDialogHeader>
          <ResponsiveDialogTitle>Remove {plugin.name}</ResponsiveDialogTitle>
          <ResponsiveDialogDescription>
            {plugin.name} installed these lexicons. Keep each one as your own,
            or remove it along with the records indexed under it.
          </ResponsiveDialogDescription>
        </ResponsiveDialogHeader>

        <div className="flex flex-col gap-4 px-4 md:px-0">
          {plugin.lexicons.map((id) => (
            <div key={id} className="flex flex-col gap-2">
              <code className="text-sm">{id}</code>
              <RadioGroup
                className="flex gap-6"
                value={choices[id] ?? "keep"}
                disabled={removing}
                onValueChange={(value) =>
                  setChoices((current) => ({
                    ...current,
                    [id]: value as LexiconDisposal,
                  }))
                }
              >
                <div className="flex items-center gap-2">
                  <RadioGroupItem value="keep" id={`keep-${id}`} />
                  <Label htmlFor={`keep-${id}`}>Keep</Label>
                </div>
                <div className="flex items-center gap-2">
                  <RadioGroupItem value="remove" id={`remove-${id}`} />
                  <Label htmlFor={`remove-${id}`}>Remove</Label>
                </div>
              </RadioGroup>
            </div>
          ))}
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
          <Button variant="outline" onClick={onClose} disabled={removing}>
            Cancel
          </Button>
          <Button
            variant="destructive"
            onClick={handleRemove}
            disabled={removing}
          >
            {removing && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
            Remove plugin
          </Button>
        </ResponsiveDialogFooter>
      </ResponsiveDialogContent>
    </ResponsiveDialog>
  );
}
