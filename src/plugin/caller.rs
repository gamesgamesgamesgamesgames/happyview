//! The script runner's identity, carried into every library call it makes so
//! a library can act as the user who ran the script rather than as itself.

use std::sync::Arc;

use crate::AppState;
use crate::auth::Claims;
use crate::repo::PdsAuth;

/// Everything a host import needs to speak to the network as the calling
/// script's user. Present only on runners that hold the user's credentials:
/// a procedure, a job created with `{ auth = true }`, and a query from a
/// signed-in caller. A record-event or label script has none, and its library
/// calls carry no session at all.
#[derive(Clone)]
pub struct CallerSession {
    pub did: String,
    /// The repo record writes default to, when the script runs on another
    /// account's behalf.
    pub delegate_did: Option<String>,
    pub claims: Arc<Claims>,
    /// Crate-visible because `PdsAuth` is: how this instance holds the user's
    /// credentials is not a plugin's business.
    pub(crate) pds_auth: Arc<PdsAuth>,
    /// The delegated account's own session, for writes to its repo. A DPoP
    /// session is keyed by the account it signs for, so the caller's session
    /// cannot write there; reads of the caller's account still use theirs.
    pub(crate) delegate_pds_auth: Option<Arc<PdsAuth>>,
    /// Set for a query's session. A query reads as the caller, for example
    /// listing their spaces on their own PDS, but it never writes: a write
    /// belongs in a procedure. Every import that writes as the caller checks
    /// [`check_may_write`](Self::check_may_write) first.
    pub read_only: bool,
    pub app_state: AppState,
    /// The PDS refusals this run's calls got, kept beside the error text the
    /// script sees so the executor never has to trust that text.
    pub(crate) refusals: Arc<PdsRefusals>,
}

/// A PDS's 4xx answer to one of the script's calls, as the host received it.
#[derive(Debug, Clone, PartialEq)]
pub struct PdsRefusal {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Default)]
pub struct PdsRefusals(std::sync::Mutex<Vec<PdsRefusal>>);

impl PdsRefusals {
    pub fn record(&self, refusal: PdsRefusal) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(refusal);
    }

    pub fn take(&self) -> Vec<PdsRefusal> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl CallerSession {
    /// Refuse a write from a read-only (query) session.
    pub fn check_may_write(&self) -> Result<(), String> {
        if self.read_only {
            return Err(
                "a query script carries the caller's session for reads only; write as \
                 the caller from a procedure instead"
                    .into(),
            );
        }
        Ok(())
    }

    /// The repo a record write targets when the caller names none.
    pub fn default_repo(&self) -> &str {
        self.delegate_did.as_deref().unwrap_or(&self.did)
    }

    /// The session a write to `repo` goes out under: the delegated account's
    /// own for its repo, the caller's for anything else. `None` names the
    /// delegated account that has no session with this app.
    pub(crate) fn auth_for(&self, repo: &str) -> Result<&PdsAuth, &str> {
        match (self.delegate_did.as_deref(), &self.delegate_pds_auth) {
            (Some(did), Some(auth)) if did == repo => Ok(auth),
            (Some(did), None) if did == repo => Err(did),
            _ => Ok(&self.pds_auth),
        }
    }
}

/// Reject a record write aimed at a repo the caller has no credentials for.
///
/// A write acts as the caller either way: the DPoP path looks up a session
/// keyed by the target DID, and the cookie path presents the caller's own
/// token. Neither can write to somebody else's repo, so such a write can never
/// succeed — the only question is how confusingly it fails.
///
/// Badly, without this check. The DPoP path dies deep in session lookup with
/// `PDS createRecord failed: not found: DPoP session not found`, which reads as
/// a broken login. That error cost one reporter several days and three
/// rewritten OAuth clients before the real answer surfaced: the instance was
/// never given access to the repo the script had redirected the write to.
///
/// Writing to another account's repo is what the `happyview.linked_repos`
/// library (`plugin::host::linked_repos`) is for.
pub fn check_writable_repo(
    repo: &str,
    caller_did: &str,
    delegate_did: Option<&str>,
) -> Result<(), String> {
    if repo == caller_did || Some(repo) == delegate_did {
        return Ok(());
    }
    Err(format!(
        "cannot write to repo {repo}: a record write acts as the caller \
         ({caller_did}), so it can only target the caller's own repo. To write \
         to another account's repo, an admin must link that repo, and the \
         script should write through require(\"happyview.linked_repos\").get(\"{repo}\") \
         instead of naming the repo."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALLER: &str = "did:plc:caller";
    const OTHER: &str = "did:plc:someoneelse";

    #[test]
    fn writes_to_the_callers_own_repo_are_allowed() {
        assert!(check_writable_repo(CALLER, CALLER, None).is_ok());
    }

    #[test]
    fn writes_to_a_delegated_repo_are_allowed() {
        let delegate = "did:plc:delegated";
        assert!(check_writable_repo(delegate, CALLER, Some(delegate)).is_ok());
        // The caller's own repo stays writable while delegating.
        assert!(check_writable_repo(CALLER, CALLER, Some(delegate)).is_ok());
    }

    #[test]
    fn writes_to_a_foreign_repo_are_refused() {
        let msg = check_writable_repo(OTHER, CALLER, None)
            .expect_err("writing to another account's repo cannot succeed");

        // The message has to name the repo that was actually targeted and
        // point at the mechanism that does work. The failure it replaces —
        // `DPoP session not found` — named neither, and reads as a broken
        // login rather than a repo the instance has no access to.
        assert!(msg.contains(OTHER), "should name the target repo: {msg}");
        assert!(msg.contains(CALLER), "should name the caller: {msg}");
        assert!(
            msg.contains("linked_repos"),
            "should point at linked repos: {msg}"
        );
        assert!(
            !msg.contains("DPoP"),
            "should not blame the caller's session: {msg}"
        );
    }

    #[test]
    fn delegating_does_not_open_up_unrelated_repos() {
        assert!(check_writable_repo(OTHER, CALLER, Some("did:plc:delegated")).is_err());
    }
}
