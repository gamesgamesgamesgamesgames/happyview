//! AT Protocol OAuth scope parsing and matching.
//!
//! Ported from `@atproto/oauth-scopes` (v0.3.1), which is the normative source:
//! proposal 0011 defines the grammar but states outright that it "does not
//! include full definitions for the initial permissions," deferring those to
//! the reference implementation. Correctness here is pinned by the interop
//! corpus in `tests/`, generated from that package — not by trusting this port.
//!
//! # What this crate does and does not answer
//!
//! It answers *semantic* questions — may this collection be created, may this
//! lexicon method be called against this audience, may this MIME type be
//! uploaded. It deliberately does **not** map XRPC method names to those
//! questions: that mapping lives inside the PDS, is not specified anywhere, and
//! is still evolving. A caller that needs it must supply it, and should only do
//! so for operations it can map unambiguously.
//!
//! # Why this is a crate
//!
//! HappyView previously had two independent scope implementations that shared
//! no code and disagreed with the reference in five separate ways, including
//! one that made `transition:generic` invisible to linked-repo authorization
//! and one that omitted the permission-set authority-containment check. One
//! implementation, pinned to a corpus, is the fix.

pub mod include;
pub mod resources;
pub mod syntax;

pub use include::{IncludeScope, IncludedPermission, LexPermission, LexPermissionSet, LexValue};
pub use resources::{
    ACCOUNT_ATTRIBUTES, AccountAction, AccountPermission, BlobPermission, IDENTITY_ATTRIBUTES,
    IdentityPermission, ManageOp, RepoAction, RepoPermission, RpcPermission, SpaceAction,
    SpacePermission, SpaceTarget, accept_covers, is_absolute_did_ref, is_accept, is_mime,
    is_space_scope,
};
pub use syntax::ScopeSyntax;

/// Split a scope string on whitespace, preserving order and dropping
/// duplicates.
pub fn parse_scope_list(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in input.split_whitespace() {
        if !out.iter().any(|s| s == token) {
            out.push(token.to_string());
        }
    }
    out
}

/// A granted scope set, answering permission questions against it.
///
/// Legacy `transition:*` scopes are honoured here rather than in the individual
/// permission types, mirroring the reference's `ScopePermissionsTransition`.
#[derive(Debug, Clone, Default)]
pub struct ScopePermissions {
    scopes: Vec<String>,
}

impl ScopePermissions {
    /// Build from a whitespace-separated scope string.
    pub fn parse(scope: &str) -> Self {
        Self {
            scopes: parse_scope_list(scope),
        }
    }

    /// Build from an already-split scope list.
    pub fn from_scopes(scopes: impl IntoIterator<Item = String>) -> Self {
        Self {
            scopes: scopes.into_iter().collect(),
        }
    }

    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    pub fn has(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
    }

    /// The broad legacy grant. Covers `repo`, `blob`, and every `rpc` whose
    /// method is not under `chat.bsky.` — but **not** `identity` or `account`,
    /// which is why `com.atproto.identity.updateHandle` stays gated even for a
    /// client holding it.
    pub fn has_transition_generic(&self) -> bool {
        self.has("transition:generic")
    }

    pub fn has_transition_email(&self) -> bool {
        self.has("transition:email")
    }

    pub fn has_transition_chat_bsky(&self) -> bool {
        self.has("transition:chat.bsky")
    }

    pub fn allows_repo(&self, collection: &str, action: RepoAction) -> bool {
        if self.has_transition_generic() {
            return true;
        }
        self.scopes
            .iter()
            .filter_map(|s| RepoPermission::parse(s))
            .any(|p| p.matches(collection, action))
    }

    pub fn allows_rpc(&self, lxm: &str, aud: &str) -> bool {
        if self.has_transition_generic() && !lxm.starts_with("chat.bsky.") {
            return true;
        }
        if self.has_transition_chat_bsky() && lxm.starts_with("chat.bsky.") {
            return true;
        }
        self.scopes
            .iter()
            .filter_map(|s| RpcPermission::parse(s))
            .any(|p| p.matches(lxm, aud))
    }

    pub fn allows_blob(&self, mime: &str) -> bool {
        if self.has_transition_generic() {
            return true;
        }
        self.scopes
            .iter()
            .filter_map(|s| BlobPermission::parse(s))
            .any(|p| p.matches(mime))
    }

    /// Whether any held `space:` grant authorizes `target` in the named space.
    ///
    /// Not covered by `transition:generic`: that grant predates spaces, so
    /// treating it as blanket space access would hand every pre-existing token
    /// permissioned data it was never granted.
    ///
    /// Grants are matched as held, so a `self` authority matches nothing. For a
    /// scope string as a PDS returns it, use [`Self::allows_space_for_user`].
    pub fn allows_space(
        &self,
        space_type: &str,
        authority: &str,
        skey: &str,
        target: SpaceTarget<'_>,
    ) -> bool {
        self.scopes
            .iter()
            .filter_map(|s| SpacePermission::parse(s))
            .any(|p| p.matches(space_type, authority, skey, target))
    }

    /// [`Self::allows_space`] for grants held by `user_did`, reading a `self`
    /// authority as that user.
    ///
    /// `authority` defaults to `self`, and a PDS returns granted scopes as the
    /// client requested them, so `self` arrives unresolved in every session a
    /// PDS issued.
    pub fn allows_space_for_user(
        &self,
        user_did: &str,
        space_type: &str,
        authority: &str,
        skey: &str,
        target: SpaceTarget<'_>,
    ) -> bool {
        self.scopes
            .iter()
            .filter_map(|s| SpacePermission::parse(s))
            .map(|p| p.with_resolved_authority(user_did))
            .any(|p| p.matches(space_type, authority, skey, target))
    }

    pub fn allows_identity(&self, attr: &str) -> bool {
        self.scopes
            .iter()
            .filter_map(|s| IdentityPermission::parse(s))
            .any(|p| p.matches(attr))
    }

    /// Is an accept pattern covered? Unlike [`Self::allows_blob`], which asks
    /// about a concrete upload, this asks whether a *grant* of `accept` would
    /// stay within what is already held — needed for subset checks, where the
    /// thing being tested is itself a pattern.
    pub fn allows_accept(&self, accept: &str) -> bool {
        if self.has_transition_generic() {
            return true;
        }
        self.scopes
            .iter()
            .filter_map(|s| BlobPermission::parse(s))
            .any(|p| p.accept.iter().any(|held| accept_covers(held, accept)))
    }

    /// Does this scope set fully contain everything `scope` would grant?
    ///
    /// Used to check a token's scopes against what a client is registered for.
    /// A permission is covered only when **every** grant it makes is covered —
    /// a token asking for create, update and delete is not satisfied by a
    /// client registered for create alone.
    ///
    /// A wildcard in `scope` asks for the wildcard specifically: the matchers
    /// compare `*` literally, so only a held `*` answers it.
    pub fn covers_scope(&self, scope: &str) -> bool {
        self.covers(scope, None)
    }

    /// [`Self::covers_scope`] for a session held by `user_did`, reading a
    /// `self` authority as that user in both `scope` and the held grants.
    ///
    /// A PDS that expands an `include:` writes the user's DID where the set
    /// says `self`, while HappyView's own expansion of the same set keeps
    /// `self`; the two only compare once both name the user.
    pub fn covers_scope_for_user(&self, user_did: &str, scope: &str) -> bool {
        self.covers(scope, Some(user_did))
    }

    fn allows_space_as(
        &self,
        user_did: Option<&str>,
        space_type: &str,
        authority: &str,
        skey: &str,
        target: SpaceTarget<'_>,
    ) -> bool {
        match user_did {
            Some(did) => self.allows_space_for_user(did, space_type, authority, skey, target),
            None => self.allows_space(space_type, authority, skey, target),
        }
    }

    fn covers(&self, scope: &str, user_did: Option<&str>) -> bool {
        if scope == "atproto" || self.has(scope) {
            return true;
        }

        let prefix = match scope.split_once([':', '?']) {
            Some((prefix, _)) => prefix,
            // Not a resource scope and not held verbatim.
            None => return false,
        };

        match prefix {
            "repo" => RepoPermission::parse(scope).is_some_and(|p| {
                p.collection.iter().all(|collection| {
                    p.action
                        .iter()
                        .all(|action| self.allows_repo(collection, *action))
                })
            }),
            "rpc" => RpcPermission::parse(scope)
                .is_some_and(|p| p.lxm.iter().all(|lxm| self.allows_rpc(lxm, &p.aud))),
            "blob" => BlobPermission::parse(scope)
                .is_some_and(|p| p.accept.iter().all(|a| self.allows_accept(a))),
            "identity" => {
                IdentityPermission::parse(scope).is_some_and(|p| self.allows_identity(&p.attr))
            }
            "space" => SpacePermission::parse(scope)
                .map(|p| match user_did {
                    Some(did) => p.with_resolved_authority(did),
                    None => p,
                })
                .is_some_and(|p| {
                    // Covered only when every grant it makes is covered: reads,
                    // each write against each collection, and each manage op.
                    let reads = p.action.iter().all(|action| {
                        let target = match action {
                            SpaceAction::Read => SpaceTarget::Read,
                            SpaceAction::ReadSelf => SpaceTarget::ReadSelf,
                            _ => return true,
                        };
                        self.allows_space_as(user_did, &p.space_type, &p.authority, &p.skey, target)
                    });
                    let writes = p.action.iter().all(|action| {
                        if matches!(action, SpaceAction::Read | SpaceAction::ReadSelf) {
                            return true;
                        }
                        p.collection.iter().all(|collection| {
                            self.allows_space_as(
                                user_did,
                                &p.space_type,
                                &p.authority,
                                &p.skey,
                                SpaceTarget::Write {
                                    action: *action,
                                    collection,
                                },
                            )
                        })
                    });
                    let manages = p.manage.iter().all(|op| {
                        self.allows_space_as(
                            user_did,
                            &p.space_type,
                            &p.authority,
                            &p.skey,
                            SpaceTarget::Manage(*op),
                        )
                    });
                    reads && writes && manages
                }),
            "account" => AccountPermission::parse(scope).is_some_and(|p| {
                p.action
                    .iter()
                    .all(|action| self.allows_account(&p.attr, *action))
            }),
            // `transition:` and `include:` are not permissions and are covered
            // only by holding the identical scope, handled above.
            _ => false,
        }
    }

    pub fn allows_account(&self, attr: &str, action: AccountAction) -> bool {
        if self.has_transition_email() && attr == "email" && action == AccountAction::Read {
            return true;
        }
        self.scopes
            .iter()
            .filter_map(|s| AccountPermission::parse(s))
            .any(|p| p.matches(attr, action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scope_list_dedupes_and_preserves_order() {
        assert_eq!(
            parse_scope_list("  atproto  repo:com.example.a \n atproto "),
            vec!["atproto", "repo:com.example.a"]
        );
    }

    #[test]
    fn transition_generic_covers_repo_and_blob() {
        let p = ScopePermissions::parse("atproto transition:generic");
        assert!(p.allows_repo("com.example.post", RepoAction::Create));
        assert!(p.allows_repo("app.bsky.feed.post", RepoAction::Delete));
        assert!(p.allows_blob("image/png"));
    }

    #[test]
    fn transition_generic_covers_rpc_except_chat_bsky() {
        let p = ScopePermissions::parse("atproto transition:generic");
        assert!(p.allows_rpc("com.example.getFeed", "did:web:x.com#svc"));
        assert!(!p.allows_rpc("chat.bsky.convo.listConvos", "did:web:x.com#svc"));
    }

    #[test]
    fn transition_chat_bsky_covers_only_chat() {
        let p = ScopePermissions::parse("atproto transition:chat.bsky");
        assert!(p.allows_rpc("chat.bsky.convo.listConvos", "did:web:x.com#svc"));
        assert!(!p.allows_rpc("com.example.getFeed", "did:web:x.com#svc"));
    }

    /// The distinction that keeps identity and account operations gated for
    /// clients holding only the broad legacy grant.
    #[test]
    fn transition_generic_does_not_cover_identity_or_account() {
        let p = ScopePermissions::parse("atproto transition:generic");
        assert!(!p.allows_identity("handle"));
        assert!(!p.allows_account("email", AccountAction::Read));
        assert!(!p.allows_account("repo", AccountAction::Manage));
    }

    #[test]
    fn transition_email_covers_only_reading_email() {
        let p = ScopePermissions::parse("atproto transition:email");
        assert!(p.allows_account("email", AccountAction::Read));
        assert!(!p.allows_account("email", AccountAction::Manage));
        assert!(!p.allows_account("status", AccountAction::Read));
    }

    #[test]
    fn granular_scopes_match_without_any_transition() {
        let p = ScopePermissions::parse(
            "atproto repo:com.example.post?action=create identity:handle account:email",
        );
        assert!(p.allows_repo("com.example.post", RepoAction::Create));
        assert!(!p.allows_repo("com.example.post", RepoAction::Delete));
        assert!(!p.allows_repo("com.other.post", RepoAction::Create));
        assert!(p.allows_identity("handle"));
        assert!(p.allows_account("email", AccountAction::Read));
    }

    #[test]
    fn malformed_scopes_are_ignored_not_fatal() {
        // A bare `rpc:` (no aud) does not parse, so it grants nothing — but it
        // must not stop the rest of the set from being honoured.
        let p = ScopePermissions::parse("atproto rpc:com.example.a repo:com.example.post");
        assert!(!p.allows_rpc("com.example.a", "did:web:x.com#svc"));
        assert!(p.allows_repo("com.example.post", RepoAction::Create));
    }
}

#[cfg(test)]
mod space_scope_set_tests {
    use super::*;

    const DID: &str = "did:plc:abc123xyz";

    #[test]
    fn a_held_grant_authorizes_a_matching_target() {
        let perms = ScopePermissions::parse("atproto space:com.example.forum?authority=*");
        assert!(perms.allows_space("com.example.forum", DID, "main", SpaceTarget::Read));
        assert!(!perms.allows_space("com.example.other", DID, "main", SpaceTarget::Read));
    }

    #[test]
    fn a_self_grant_covers_only_the_holders_own_spaces() {
        // `authority` defaults to `self`, and a PDS stores the grant that way.
        let perms =
            ScopePermissions::parse("atproto space:com.example.forum?collection=com.example.a");
        let write = SpaceTarget::Write {
            action: SpaceAction::Create,
            collection: "com.example.a",
        };

        assert!(perms.allows_space_for_user(DID, "com.example.forum", DID, "main", write));
        assert!(!perms.allows_space_for_user(
            DID,
            "com.example.forum",
            "did:plc:someoneelse",
            "main",
            write
        ));
        // Unresolved, `self` names no authority at all.
        assert!(!perms.allows_space("com.example.forum", DID, "main", write));
    }

    #[test]
    fn transition_generic_does_not_confer_space_access() {
        let perms = ScopePermissions::parse("transition:generic");
        assert!(!perms.allows_space("com.example.forum", DID, "main", SpaceTarget::Read));
    }

    #[test]
    fn covers_scope_for_user_reads_self_as_the_user_on_both_sides() {
        const DID: &str = "did:plc:user";
        let implied = ScopePermissions::parse("space:com.example.inbox?action=read&manage=create");
        let named = format!("space:com.example.inbox?authority={DID}&action=read&manage=create");
        assert!(!implied.covers_scope(&named));
        assert!(implied.covers_scope_for_user(DID, &named));
        assert!(!implied.covers_scope_for_user("did:plc:other", &named));

        let held = ScopePermissions::parse(&named);
        assert!(held.covers_scope_for_user(DID, "space:com.example.inbox?action=read"));
        assert!(
            !held.covers_scope_for_user("did:plc:other", "space:com.example.inbox?action=read")
        );
        assert!(
            !held.covers_scope_for_user(DID, "space:com.example.inbox?authority=*&action=read")
        );
    }

    #[test]
    fn covers_scope_requires_every_grant_to_be_covered() {
        let held = ScopePermissions::parse("space:com.example.forum?authority=*&action=read");
        assert!(held.covers_scope("space:com.example.forum?authority=*&action=read"));

        // Asking for writes is not satisfied by a read-only grant.
        assert!(!held.covers_scope(
            "space:com.example.forum?authority=*&action=create&collection=com.example.a"
        ));
        // Nor is management.
        assert!(!held.covers_scope("space:com.example.forum?authority=*&manage=update"));
    }

    #[test]
    fn covers_scope_honours_wildcards_in_the_held_grant() {
        let held = ScopePermissions::parse("space:*?authority=*&collection=*");
        assert!(held.covers_scope(
            "space:com.example.forum?authority=*&collection=com.example.a&action=create"
        ));
    }
}
