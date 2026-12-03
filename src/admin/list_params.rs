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

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Dir {
    Asc,
    Desc,
}

impl Dir {
    pub(super) fn apply(self, ordering: Ordering) -> Ordering {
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

/// A stored timestamp as the time it names, whatever form it was written in,
/// for sorting; `None` when absent or unreadable.
pub(super) fn time(at: Option<&str>) -> Option<chrono::DateTime<chrono::Utc>> {
    at.and_then(crate::db::read_timestamp)
}

/// `value` read against the values a filter accepts.
pub(super) fn one_of(name: &str, value: Option<&str>, accepted: &[&str]) -> Result<(), AppError> {
    match value {
        Some(value) if !accepted.contains(&value) => Err(AppError::BadRequest(format!(
            "{name} must be one of: {}",
            accepted.join(", ")
        ))),
        _ => Ok(()),
    }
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
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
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
/// when the caller asked for no page, `{"<key>": [...], "cursor": ...}` when
/// it did. Each item serializes as its own type does, fields in order.
pub(super) enum Listed<T> {
    Bare(Vec<T>),
    Paged {
        key: &'static str,
        items: Vec<T>,
        cursor: Option<String>,
    },
}

impl<T> Listed<T> {
    pub(super) fn new(
        key: &'static str,
        items: Vec<T>,
        paged: bool,
        cursor: Option<String>,
    ) -> Self {
        if paged {
            Listed::Paged { key, items, cursor }
        } else {
            Listed::Bare(items)
        }
    }
}

impl<T: Serialize> Serialize for Listed<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Listed::Bare(items) => items.serialize(serializer),
            Listed::Paged { key, items, cursor } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry(key, items)?;
                map.serialize_entry("cursor", cursor)?;
                map.end()
            }
        }
    }
}

/// `a` against `b` in `dir`, with a missing value after every present one
/// whichever way the list runs.
pub(super) fn compare_present<T: Ord>(a: &Option<T>, b: &Option<T>, dir: Dir) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => dir.apply(a.cmp(b)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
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
        for bad in ["", "3", "ox", "o-1", "o+3", "o"] {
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
    fn a_missing_value_sorts_last_either_way() {
        let mut values = vec![None, Some(2), Some(1)];
        values.sort_by(|a, b| compare_present(a, b, Dir::Asc));
        assert_eq!(values, [Some(1), Some(2), None]);
        values.sort_by(|a, b| compare_present(a, b, Dir::Desc));
        assert_eq!(values, [Some(2), Some(1), None]);
    }

    #[test]
    fn a_page_keeps_its_items_fields_in_order() {
        #[derive(Serialize)]
        struct Row {
            z: u8,
            a: u8,
        }
        let bare =
            serde_json::to_string(&Listed::new("rows", vec![Row { z: 1, a: 2 }], false, None))
                .unwrap();
        assert_eq!(bare, r#"[{"z":1,"a":2}]"#);
        let paged = serde_json::to_string(&Listed::new(
            "rows",
            vec![Row { z: 1, a: 2 }],
            true,
            Some("o1".into()),
        ))
        .unwrap();
        assert_eq!(paged, r#"{"rows":[{"z":1,"a":2}],"cursor":"o1"}"#);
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
