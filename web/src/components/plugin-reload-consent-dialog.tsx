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
import { CapabilityConsent } from "@/components/plugin-capabilities";
import type { PluginPreview } from "@/lib/api";
import { reloadPreviewed } from "@/lib/plugin-reload";
import type {
  CapabilityEntry,
  PluginSummary,
  ShippedLexicon,
} from "@/types/plugins";

interface PluginReloadConsentDialogProps {
  plugin: PluginSummary | null;
  /** The manifest the reload would load, and what it adds. `null` closes
   * the dialog. */
  consent: {
    preview: PluginPreview;
    added: CapabilityEntry[];
    addedLexicons: ShippedLexicon[];
  } | null;
  onClose: () => void;
  onReloaded: (reloaded: PluginSummary) => void;
}

/** Asks for consent to what a reloaded manifest adds before reloading it. */
export function PluginReloadConsentDialog({
  plugin,
  consent,
  onClose,
  onReloaded,
}: PluginReloadConsentDialogProps) {
  const [accepted, setAccepted] = useState(false);
  const [reloading, setReloading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setAccepted(false);
    setError(null);
  }, [consent]);

  if (!plugin || !consent) return null;

  const handleReload = async () => {
    setReloading(true);
    setError(null);
    try {
      onReloaded(await reloadPreviewed(plugin.id, consent.preview));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setReloading(false);
    }
  };

  return (
    <ResponsiveDialog
      open
      onOpenChange={(open) => {
        if (!open && !reloading) onClose();
      }}
    >
      <ResponsiveDialogContent>
        <ResponsiveDialogHeader>
          <ResponsiveDialogTitle>Reload {plugin.name}</ResponsiveDialogTitle>
          <ResponsiveDialogDescription>
            The manifest at its URL now asks for permissions this plugin
            doesn&apos;t have.
          </ResponsiveDialogDescription>
        </ResponsiveDialogHeader>

        <div className="flex flex-col gap-4 px-4 md:px-0">
          <CapabilityConsent
            id="reload-capabilities-consent"
            entries={consent.added}
            lexicons={consent.addedLexicons}
            allowedHosts={consent.preview.allowed_hosts}
            accepted={accepted}
            onAcceptedChange={setAccepted}
            disabled={reloading}
          />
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
          <Button variant="outline" onClick={onClose} disabled={reloading}>
            Cancel
          </Button>
          <Button onClick={handleReload} disabled={!accepted || reloading}>
            {reloading && <Loader2 className="mr-2 h-4 w-4 animate-spin" />}
            Reload
          </Button>
        </ResponsiveDialogFooter>
      </ResponsiveDialogContent>
    </ResponsiveDialog>
  );
}
