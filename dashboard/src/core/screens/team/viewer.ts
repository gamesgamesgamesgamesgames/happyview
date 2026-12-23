import type { Caller, TeamMember } from "../../data/types";

export type Viewer = { ready: boolean; all: boolean; holds: (key: string) => boolean; did?: string; unknown?: boolean; permissions?: readonly string[] };

/** The viewer from the team as loaded: `useViewer` without the request. */
export function resolveViewer(team: { status: "loading" } | { status: "error" } | { status: "ready"; data: TeamMember[] }, viewerDid?: string): Viewer {
  // Nothing is offered until the viewer is known.
  if (team.status === "loading") return { ready: false, all: false, holds: () => false };
  if (team.status === "error") {
    // A named viewer who can't read the team (no users:read) can't be told
    // apart from one who holds nothing, so nothing is offered.
    if (viewerDid) return { ready: true, all: false, holds: () => false, did: viewerDid };
    // The owner can't read it only on a failure: the instance still refuses
    // what isn't held, so everything is offered and the picker says why.
    return { ready: true, all: false, holds: () => true, unknown: true };
  }
  const me = viewerDid ? team.data.find((m) => m.did === viewerDid) : team.data.find((m) => m.isSuper);
  if (!me) return { ready: true, all: false, holds: () => false };
  const held = new Set(me.permissions);
  return { ready: true, all: me.isSuper, holds: (key) => me.isSuper || held.has(key), did: me.did, permissions: me.permissions };
}

/** The viewer the instance says the caller is. */
export function callerViewer(caller: Caller): Viewer {
  const held = new Set(caller.permissions);
  return { ready: true, all: caller.isSuper, holds: (key) => caller.isSuper || held.has(key), did: caller.did, permissions: caller.permissions };
}

/** The Team actions the viewer's users:* permissions allow; none until the viewer is known. */
export function teamActions(viewer: Pick<Viewer, "ready" | "holds">): { canAdd: boolean; canChange: boolean; canRemove: boolean } {
  return {
    canAdd: viewer.ready && viewer.holds("users:create"),
    canChange: viewer.ready && viewer.holds("users:update"),
    canRemove: viewer.ready && viewer.holds("users:delete"),
  };
}
