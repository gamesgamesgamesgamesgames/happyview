import type { AdminApi } from "../data/api";
import type { LexiconDetail } from "../data/types";
import type { Child } from "../dom/h";
import { createStore } from "../store";

/** Where the host adds its own parts to core's screens. */
export type CoreExtensions = {
  /** Where to change instance domains when the host manages them. */
  managedDomains?: () => Child;
  /** Above Team's list: access the host grants outside the instance's own users. */
  teamNote?: () => Child;
  /** Under a lexicon's publishing destination, such as a managed account's note. */
  destinationHint?: (lexicon: LexiconDetail) => Child;
};

/** Where core's screens are mounted: nothing at the root, else a path with no trailing slash. */
export type MountPath = "" | `/${string}`;

export type CoreInstance = {
  /** Changes when the instance does, so its screens set up again. */
  key: string;
  api: AdminApi;
  /** Where core's screens are mounted, for example `/projects/cartridge`. */
  basePath: MountPath;
  /** The signed-in account's DID, when the host knows it. */
  viewerDid?: string;
  extensions?: CoreExtensions;
};

export type HostedInstance =
  | { status: "loading"; label: string }
  | { status: "failed"; title: string; message: string; retry?: () => void }
  | { status: "empty"; title: string; body?: string }
  | { status: "ready"; instance: CoreInstance };

/** The instance core's screens manage, as the host resolves it. */
export const hosted = createStore<HostedInstance>({ status: "loading", label: "Loading…" });
