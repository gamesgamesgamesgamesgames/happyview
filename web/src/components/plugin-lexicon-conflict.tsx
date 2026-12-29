import Link from "next/link";

import { LifecycleNotice } from "@/components/plugin-lifecycle";
import type { HeldLexicon } from "@/lib/api";
import { changeText, onlyAdds } from "@/lib/lexicon-changes";
import { installedPluginHref } from "@/lib/plugin-routes";

function lexiconHref(id: string): string {
  return `/dashboard/lexicons/${encodeURIComponent(id)}`;
}

function DeleteIt({ lexicon }: { lexicon: HeldLexicon }) {
  return (
    <>
      This instance already has it.{" "}
      <Link className="underline" href={lexiconHref(lexicon.id)}>
        Delete it
      </Link>
      , leaving its indexed records unticked so they stay, then install this
      plugin.
    </>
  );
}

function WayForward({ lexicon }: { lexicon: HeldLexicon }) {
  const holder = lexicon.held_by;
  switch (holder?.kind) {
    case "plugin":
      return (
        <>
          The plugin{" "}
          <Link className="underline" href={installedPluginHref(holder.id)}>
            {holder.id}
          </Link>{" "}
          installed it. Uninstall that plugin and choose to remove this lexicon,
          then install this one.
        </>
      );
    case "project":
      return (
        <>
          The deployed project declares it. Remove it from happyview.toml, then
          install this plugin.
        </>
      );
    case "network":
      if (onlyAdds(lexicon.changes)) {
        return (
          <>
            This plugin uses changes the lexicon&apos;s publisher hasn&apos;t
            published yet. Ask the plugin&apos;s author, or wait for the
            publisher to update it.
          </>
        );
      }
      return <DeleteIt lexicon={lexicon} />;
    case "manual":
    default:
      return <DeleteIt lexicon={lexicon} />;
  }
}

/** Each lexicon that stops a plugin installing, and how to clear it. */
export function LexiconConflictNotice({
  lexicons,
}: {
  lexicons: HeldLexicon[];
}) {
  return (
    <LifecycleNotice
      tone="warning"
      title={
        lexicons.length === 1
          ? "A lexicon on this instance conflicts with this plugin"
          : "Lexicons on this instance conflict with this plugin"
      }
    >
      <ul className="flex flex-col gap-2">
        {lexicons.map((lexicon) => (
          <li key={lexicon.id}>
            <code className="text-xs">{lexicon.id}</code>:{" "}
            <WayForward lexicon={lexicon} />
            {lexicon.changes && lexicon.changes.length > 0 && (
              <ul className="mt-1 text-xs text-muted-foreground">
                {lexicon.changes.map((change) => (
                  <li key={changeText(change)}>{changeText(change)}</li>
                ))}
              </ul>
            )}
          </li>
        ))}
      </ul>
    </LifecycleNotice>
  );
}
