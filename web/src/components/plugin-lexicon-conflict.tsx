import Link from "next/link";

import { LifecycleNotice } from "@/components/plugin-lifecycle";
import type { HeldLexicon } from "@/lib/api";
import { installedPluginHref } from "@/lib/plugin-routes";

function lexiconHref(id: string): string {
  return `/dashboard/lexicons/${encodeURIComponent(id)}`;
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
          installed a different version. Uninstall it, then install this one.
        </>
      );
    case "project":
      return (
        <>
          The deployed project declares a different version. Remove it from
          happyview.toml, then install this plugin.
        </>
      );
    case "manual":
    case "network":
    default:
      return (
        <>
          This instance has a different version.{" "}
          <Link className="underline" href={lexiconHref(lexicon.id)}>
            Delete it
          </Link>{" "}
          (its records stay), then install this plugin.
        </>
      );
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
          </li>
        ))}
      </ul>
    </LifecycleNotice>
  );
}
