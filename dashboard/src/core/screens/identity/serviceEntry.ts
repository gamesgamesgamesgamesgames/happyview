/** A service entry's fragment id, as HappyView takes it. */
export const FRAGMENT_ID = /^#?[a-zA-Z][a-zA-Z0-9_-]*$/;

/**
 * The service entry setup offers when the DID document has none, pre-filled
 * and editable (MARVIN, Dec 3). spaces-fix: HappyView matches whatever
 * fragment an app's client names in atproto-proxy, so this is a neutral
 * suggestion (not BskyAppView, which would claim a Bluesky AppView).
 */
export const DEFAULT_SERVICE = { fragment: "atproto_appview", type: "AtprotoAppView" };

/** Beside the fragment, wherever one is entered. */
export const FRAGMENT_HINT = "Use the fragment your app's client sends in atproto-proxy.";

/** A verification method's name (its fragment without #), as HappyView takes it. */
export const METHOD_NAME = /^[A-Za-z0-9_]+$/;

/** Keys HappyView or spaces own: #atproto is the identity's signing key, #atproto_space is the spaces key. */
export const RESERVED_METHODS = ["atproto", "atproto_space"];
