//! The search, sort and page parameters the admin list routes share.
//!
//! - `q`: a case-insensitive substring, matched against the fields each route
//!   names.
//! - `sort`: one of the keys each route names. Any other is a `400`.
//! - `dir`: `asc` or `desc`. Each route picks its own default.
//! - `limit` and `cursor`: a page, and where the next one starts.
//!
//! A route that has always answered with a bare array keeps doing so when it
//! is sent neither `limit` nor `cursor`, with `q`, `sort` and its filters
//! still applied. Sent either, it answers `{"<items>": [...], "cursor": ...}`,
//! where `cursor` is `null` on the last page.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Dir {
    Asc,
    Desc,
}

impl Dir {
    pub(super) fn apply(self, ordering: std::cmp::Ordering) -> std::cmp::Ordering {
        match self {
            Dir::Asc => ordering,
            Dir::Desc => ordering.reverse(),
        }
    }
}

/// A `sort` key read against the keys a route accepts.
pub(super) fn sort_key<'a>(
    sort: Option<&str>,
    accepted: &[&'a str],
) -> Result<Option<&'a str>, AppError> {
    let Some(sort) = sort else {
        return Ok(None);
    };
    accepted
        .iter()
        .find(|key| **key == sort)
        .copied()
        .map(Some)
        .ok_or_else(|| {
            AppError::BadRequest(format!("sort must be one of: {}", accepted.join(", ")))
        })
}

/// Whether `q` (already lowercased) is in any of `fields`, ignoring case.
/// An empty `q` matches everything.
pub(super) fn matches_q<'a>(q: &str, fields: impl IntoIterator<Item = Option<&'a str>>) -> bool {
    q.is_empty()
        || fields
            .into_iter()
            .flatten()
            .any(|field| field.to_lowercase().contains(q))
}

/// `q` trimmed and lowercased, ready for [`matches_q`].
pub(super) fn normalized_q(q: Option<&str>) -> String {
    q.map(|q| q.trim().to_lowercase()).unwrap_or_default()
}

const CURSOR_PREFIX: &str = "o";

/// One page of an already filtered and sorted list, and the cursor for the
/// next, or `None` when the list ends here. `None` for both `limit` and
/// `cursor` is the whole list.
pub(super) fn page<T>(
    items: Vec<T>,
    limit: Option<i64>,
    cursor: Option<&str>,
    max_limit: i64,
) -> Result<(Vec<T>, Option<String>), AppError> {
    let start = match cursor {
        None => 0,
        Some(cursor) => cursor
            .strip_prefix(CURSOR_PREFIX)
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| AppError::BadRequest("cursor is not one this route issued".into()))?,
    };
    let limit = match limit {
        None if cursor.is_none() => return Ok((items, None)),
        None => max_limit,
        Some(limit) => limit.clamp(1, max_limit),
    } as usize;
    let total = items.len();
    let page: Vec<T> = items.into_iter().skip(start).take(limit).collect();
    let end = start + page.len();
    let next = (end < total).then(|| format!("{CURSOR_PREFIX}{end}"));
    Ok((page, next))
}

/// The answer for a route that has always returned a bare array: the array
/// when the caller asked for no page, the envelope when it did.
pub(super) fn listed<T: serde::Serialize>(
    key: &str,
    items: Vec<T>,
    paged: bool,
    cursor: Option<String>,
) -> Result<Value, AppError> {
    let items = serde_json::to_value(items)
        .map_err(|e| AppError::Internal(format!("failed to encode {key}: {e}")))?;
    Ok(if paged {
        json!({ key: items, "cursor": cursor })
    } else {
        items
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_limit_or_cursor_is_the_whole_list() {
        let (items, next) = page(vec![1, 2, 3], None, None, 2).unwrap();
        assert_eq!(items, [1, 2, 3]);
        assert_eq!(next, None);
    }

    #[test]
    fn pages_follow_their_cursors_to_the_end() {
        let (first, next) = page((1..=5).collect(), Some(2), None, 100).unwrap();
        assert_eq!(first, [1, 2]);
        let (second, next) = page((1..=5).collect(), Some(2), next.as_deref(), 100).unwrap();
        assert_eq!(second, [3, 4]);
        let (last, next) = page((1..=5).collect(), Some(2), next.as_deref(), 100).unwrap();
        assert_eq!(last, [5]);
        assert_eq!(next, None);
    }

    #[test]
    fn a_limit_is_held_to_the_routes_maximum() {
        let (items, next) = page((1..=5).collect(), Some(500), None, 3).unwrap();
        assert_eq!(items, [1, 2, 3]);
        assert_eq!(next.as_deref(), Some("o3"));
        let (items, _) = page((1..=5).collect(), Some(0), None, 3).unwrap();
        assert_eq!(items, [1]);
    }

    #[test]
    fn a_cursor_it_did_not_issue_is_refused() {
        for bad in ["", "3", "ox", "o-1"] {
            assert!(page(vec![1], Some(1), Some(bad), 10).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_unknown_sort_key_is_refused() {
        assert_eq!(sort_key(Some("id"), &["id", "type"]).unwrap(), Some("id"));
        assert_eq!(sort_key(None, &["id"]).unwrap(), None);
        assert!(sort_key(Some("nope"), &["id", "type"]).is_err());
    }

    #[test]
    fn q_matches_any_field_ignoring_case() {
        let q = normalized_q(Some("  Feed "));
        assert!(matches_q(&q, [Some("app.bsky.FEED.post"), None]));
        assert!(matches_q(&q, [None, Some("A feed generator")]));
        assert!(!matches_q(&q, [Some("app.bsky.actor.profile"), None]));
        assert!(matches_q(&normalized_q(None), [None]));
    }
}
