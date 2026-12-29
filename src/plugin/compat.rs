//! Whether a plugin version runs on this HappyView, by the requirement its
//! registry artifact declares under `requires["env:happyview"]`.

use semver::{Comparator, Op, Version, VersionReq};

/// The `requires` key naming HappyView itself.
pub const HAPPYVIEW: &str = "env:happyview";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Incompatible {
    #[error("needs HappyView {minimum} or later; this instance runs {running}")]
    TooOld { minimum: String, running: String },
    #[error("needs HappyView {requirement}; this instance runs {running}")]
    Unmet {
        requirement: String,
        running: String,
    },
    #[error("declares a HappyView requirement that can't be read: '{0}'")]
    Unreadable(String),
}

/// Whether `running` meets `requirement`. Prereleases order as semver orders
/// them, so `>=3.0.0-beta.51` holds for `3.0.0-beta.53` and `3.1.0-alpha.1`
/// alike. A `running` that isn't a version can't be judged and passes.
pub fn check(requirement: &str, running: &str) -> Result<(), Incompatible> {
    let req = VersionReq::parse(requirement.trim())
        .map_err(|_| Incompatible::Unreadable(requirement.to_owned()))?;
    let Ok(version) = Version::parse(running) else {
        return Ok(());
    };
    if req.comparators.iter().all(|c| holds(c, &version)) {
        return Ok(());
    }
    Err(match req.comparators.as_slice() {
        [c] if c.op == Op::GreaterEq => Incompatible::TooOld {
            minimum: bound(c).to_string(),
            running: running.to_owned(),
        },
        _ => Incompatible::Unmet {
            requirement: requirement.trim().to_owned(),
            running: running.to_owned(),
        },
    })
}

/// [`check`] against this build's release. An unstamped build names no
/// release, so it runs anything.
pub fn check_here(requirement: Option<&str>) -> Result<(), Incompatible> {
    match (requirement, crate::version::released()) {
        (Some(requirement), Some(running)) => check(requirement, running),
        _ => Ok(()),
    }
}

/// Whether `version` meets `requirement`, prereleases ordered as [`check`]
/// orders them.
pub fn meets(requirement: &VersionReq, version: &Version) -> bool {
    requirement.comparators.iter().all(|c| holds(c, version))
}

fn holds(c: &Comparator, version: &Version) -> bool {
    let order = version.cmp(&bound(c));
    match c.op {
        Op::Exact => order.is_eq(),
        Op::Greater => order.is_gt(),
        Op::GreaterEq => order.is_ge(),
        Op::Less => order.is_lt(),
        Op::LessEq => order.is_le(),
        _ => c.matches(version),
    }
}

fn bound(c: &Comparator) -> Version {
    Version {
        major: c.major,
        minor: c.minor.unwrap_or(0),
        patch: c.patch.unwrap_or(0),
        pre: c.pre.clone(),
        build: semver::BuildMetadata::EMPTY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_prerelease_meets_a_prerelease_minimum() {
        assert_eq!(check(">=3.0.0-beta.51", "3.0.0-beta.53"), Ok(()));
        assert_eq!(check(">=3.0.0-beta.51", "3.0.0-beta.51"), Ok(()));
        assert_eq!(check(">=3.0.0-beta.51", "3.0.0"), Ok(()));
        assert_eq!(check(">=3.0.0-beta.51", "3.1.0-alpha.1"), Ok(()));
    }

    #[test]
    fn an_older_release_is_refused_naming_both_versions() {
        let err = check(">=3.0.0-beta.51", "3.0.0-beta.49").unwrap_err();
        assert_eq!(
            err,
            Incompatible::TooOld {
                minimum: "3.0.0-beta.51".into(),
                running: "3.0.0-beta.49".into(),
            }
        );
        assert_eq!(
            err.to_string(),
            "needs HappyView 3.0.0-beta.51 or later; this instance runs 3.0.0-beta.49"
        );
    }

    #[test]
    fn a_range_is_refused_as_written() {
        let err = check(">=3.0.0-beta.40, <3.0.0-beta.50", "3.0.0-beta.53").unwrap_err();
        assert!(matches!(err, Incompatible::Unmet { .. }), "{err}");
        assert_eq!(
            check(">=3.0.0-beta.40, <3.0.0-beta.50", "3.0.0-beta.45"),
            Ok(())
        );
    }

    #[test]
    fn an_unreadable_requirement_is_refused() {
        assert!(matches!(
            check("three or later", "3.0.0-beta.53"),
            Err(Incompatible::Unreadable(_))
        ));
    }

    #[test]
    fn a_running_version_that_isnt_one_passes() {
        assert_eq!(check(">=3.0.0-beta.51", "dev"), Ok(()));
    }
}
