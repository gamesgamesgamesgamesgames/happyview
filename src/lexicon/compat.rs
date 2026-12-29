//! Whether one copy of a lexicon is a compatible evolution of another.
//!
//! Follows atproto's lexicon evolution rules: a copy that only adds optional
//! things extends the other, and anything else is a breaking change. Every
//! constraint change counts as breaking.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Map, Value};

/// How a shipped copy of a lexicon relates to the one already here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LexiconMatch {
    Compatible(Compatibility),
    /// Neither evolves from the other: what the shipped copy breaks.
    Incompatible(Vec<Change>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Compatibility {
    Identical,
    /// Differs only in descriptions, or in the order of `enum` or `accept`.
    Equivalent,
    /// The shipped copy adds to the existing one, and breaks nothing.
    Extends,
    /// The existing copy adds to the shipped one, and breaks nothing.
    ExtendedBy,
}

/// One difference between two copies, at a dotted path into the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub path: String,
    #[serde(flatten)]
    pub kind: ChangeKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChangeKind {
    AddedDefinition,
    /// A `main` definition where there was none, which changes what the
    /// lexicon is.
    AddedMainDefinition,
    RemovedDefinition,
    AddedProperty,
    AddedRequiredProperty,
    RemovedProperty,
    BecameRequired,
    BecameOptional,
    NullableChanged,
    TypeChanged {
        from: String,
        to: String,
    },
    KeyChanged,
    RefChanged,
    AddedUnionRef,
    RemovedUnionRef,
    ClosedChanged,
    AddedKnownValue,
    RemovedKnownValue,
    EnumChanged,
    ConstChanged,
    DefaultChanged,
    ConstraintChanged {
        name: String,
    },
    AddedError,
    RemovedError,
    AddedBody,
    RemovedBody,
    EncodingChanged,
    Changed {
        name: String,
    },
}

impl ChangeKind {
    fn is_addition(&self) -> bool {
        matches!(
            self,
            Self::AddedDefinition
                | Self::AddedProperty
                | Self::AddedUnionRef
                | Self::AddedKnownValue
                | Self::AddedError
        )
    }
}

const CONSTRAINTS: &[&str] = &[
    "minLength",
    "maxLength",
    "minGraphemes",
    "maxGraphemes",
    "minimum",
    "maximum",
    "format",
    "accept",
    "maxSize",
];

/// How `shipped` relates to `existing`.
pub fn compare(existing: &Value, shipped: &Value) -> LexiconMatch {
    let (a, b) = (normalize(existing, true), normalize(shipped, true));
    let forward = diff(&a, &b);
    if forward.is_empty() {
        let same = normalize(existing, false) == normalize(shipped, false);
        return LexiconMatch::Compatible(if same {
            Compatibility::Identical
        } else {
            Compatibility::Equivalent
        });
    }
    if forward.iter().all(|c| c.kind.is_addition()) {
        return LexiconMatch::Compatible(Compatibility::Extends);
    }
    if diff(&b, &a).iter().all(|c| c.kind.is_addition()) {
        return LexiconMatch::Compatible(Compatibility::ExtendedBy);
    }
    LexiconMatch::Incompatible(
        forward
            .into_iter()
            .filter(|c| !c.kind.is_addition())
            .collect(),
    )
}

/// Everything `shipped` changes from `existing`, additions included.
pub fn changes(existing: &Value, shipped: &Value) -> Vec<Change> {
    diff(&normalize(existing, true), &normalize(shipped, true))
}

/// `lexicon` without `$type` and `revision` at every depth, nor descriptions
/// when `strip_descriptions`, with each ref spelled in full.
fn normalize(lexicon: &Value, strip_descriptions: bool) -> Value {
    let id = lexicon
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut out = lexicon.clone();
    walk(&mut out, id, strip_descriptions, false);
    out
}

fn walk(value: &mut Value, id: &str, strip_descriptions: bool, names: bool) {
    match value {
        Value::Object(map) => {
            if !names {
                map.remove("$type");
                map.remove("revision");
                if strip_descriptions {
                    map.remove("description");
                }
                if let Some(Value::String(r)) = map.get_mut("ref") {
                    *r = full_ref(r, id);
                }
                if let Some(Value::Array(refs)) = map.get_mut("refs") {
                    for r in refs.iter_mut() {
                        if let Value::String(s) = r {
                            *s = full_ref(s, id);
                        }
                    }
                }
            }
            for (key, child) in map.iter_mut() {
                let child_names = !names && (key == "properties" || key == "defs");
                walk(child, id, strip_descriptions, child_names);
            }
        }
        Value::Array(items) => {
            for item in items {
                walk(item, id, strip_descriptions, false);
            }
        }
        _ => {}
    }
}

fn full_ref(r: &str, id: &str) -> String {
    let full = match r.strip_prefix('#') {
        Some(name) => format!("{id}#{name}"),
        None => r.to_string(),
    };
    match full.strip_suffix("#main") {
        Some(nsid) => nsid.to_string(),
        None => full,
    }
}

struct Diff {
    changes: Vec<Change>,
}

impl Diff {
    fn push(&mut self, path: &str, kind: ChangeKind) {
        self.changes.push(Change {
            path: path.to_string(),
            kind,
        });
    }
}

fn diff(a: &Value, b: &Value) -> Vec<Change> {
    let mut d = Diff {
        changes: Vec::new(),
    };
    for key in ["lexicon", "id"] {
        if a.get(key) != b.get(key) {
            d.push("", ChangeKind::Changed { name: key.into() });
        }
    }
    let empty = Map::new();
    let defs = |v: &Value| v.get("defs").and_then(Value::as_object).cloned();
    let (da, db) = (
        defs(a).unwrap_or_else(|| empty.clone()),
        defs(b).unwrap_or(empty),
    );
    for name in keys(&da, &db) {
        let path = format!("defs.{name}");
        match (da.get(&name), db.get(&name)) {
            (Some(x), Some(y)) => schema(&mut d, &path, x, y),
            (Some(_), None) => d.push(&path, ChangeKind::RemovedDefinition),
            (None, Some(_)) if name == "main" => d.push(&path, ChangeKind::AddedMainDefinition),
            (None, Some(_)) => d.push(&path, ChangeKind::AddedDefinition),
            (None, None) => {}
        }
    }
    d.changes
}

fn keys(a: &Map<String, Value>, b: &Map<String, Value>) -> BTreeSet<String> {
    a.keys().chain(b.keys()).cloned().collect()
}

fn strings(v: Option<&Value>) -> BTreeSet<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

fn type_of(v: &Value) -> &str {
    v.get("type").and_then(Value::as_str).unwrap_or_default()
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn schema(d: &mut Diff, path: &str, a: &Value, b: &Value) {
    let (ta, tb) = (type_of(a), type_of(b));
    if ta != tb {
        d.push(
            path,
            ChangeKind::TypeChanged {
                from: ta.into(),
                to: tb.into(),
            },
        );
        return;
    }
    let handled: &[&str] = match ta {
        "record" => {
            if a.get("key") != b.get("key") {
                d.push(path, ChangeKind::KeyChanged);
            }
            optional_schema(d, &join(path, "record"), a.get("record"), b.get("record"));
            &["key", "record"]
        }
        "query" | "procedure" | "subscription" => {
            optional_schema(
                d,
                &join(path, "parameters"),
                a.get("parameters"),
                b.get("parameters"),
            );
            for body in ["input", "output", "message"] {
                self::body(d, &join(path, body), a.get(body), b.get(body));
            }
            let (ea, eb) = (error_names(a), error_names(b));
            for name in ea.difference(&eb) {
                d.push(
                    &join(path, &format!("errors.{name}")),
                    ChangeKind::RemovedError,
                );
            }
            for name in eb.difference(&ea) {
                d.push(
                    &join(path, &format!("errors.{name}")),
                    ChangeKind::AddedError,
                );
            }
            &["parameters", "input", "output", "message", "errors"]
        }
        "object" | "params" => {
            object(d, path, a, b);
            &["properties", "required", "nullable"]
        }
        "array" => {
            optional_schema(d, &join(path, "items"), a.get("items"), b.get("items"));
            &["items"]
        }
        "union" => {
            let closed = |v: &Value| v.get("closed").and_then(Value::as_bool).unwrap_or(false);
            let (ca, cb) = (closed(a), closed(b));
            if ca != cb {
                d.push(path, ChangeKind::ClosedChanged);
            }
            let (ra, rb) = (strings(a.get("refs")), strings(b.get("refs")));
            if ra.difference(&rb).next().is_some() {
                d.push(path, ChangeKind::RemovedUnionRef);
            }
            if rb.difference(&ra).next().is_some() {
                d.push(
                    path,
                    if ca || cb {
                        ChangeKind::Changed {
                            name: "refs".into(),
                        }
                    } else {
                        ChangeKind::AddedUnionRef
                    },
                );
            }
            &["closed", "refs"]
        }
        "ref" => {
            if a.get("ref") != b.get("ref") {
                d.push(path, ChangeKind::RefChanged);
            }
            &["ref"]
        }
        _ => {
            let (ka, kb) = (strings(a.get("knownValues")), strings(b.get("knownValues")));
            if ka.difference(&kb).next().is_some() {
                d.push(path, ChangeKind::RemovedKnownValue);
            }
            if kb.difference(&ka).next().is_some() {
                d.push(path, ChangeKind::AddedKnownValue);
            }
            if !same_set(a.get("enum"), b.get("enum")) {
                d.push(path, ChangeKind::EnumChanged);
            }
            for (key, kind) in [
                ("const", ChangeKind::ConstChanged),
                ("default", ChangeKind::DefaultChanged),
            ] {
                if a.get(key) != b.get(key) {
                    d.push(path, kind);
                }
            }
            &["knownValues", "enum", "const", "default"]
        }
    };
    let (ma, mb) = match (a.as_object(), b.as_object()) {
        (Some(ma), Some(mb)) => (ma, mb),
        _ => {
            if a != b {
                d.push(path, ChangeKind::Changed { name: "".into() });
            }
            return;
        }
    };
    for key in keys(ma, mb) {
        if key == "type" || handled.contains(&key.as_str()) || ma.get(&key) == mb.get(&key) {
            continue;
        }
        if key == "accept" && same_set(ma.get(&key), mb.get(&key)) {
            continue;
        }
        let kind = if CONSTRAINTS.contains(&key.as_str()) {
            ChangeKind::ConstraintChanged { name: key }
        } else {
            ChangeKind::Changed { name: key }
        };
        d.push(path, kind);
    }
}

/// Whether two arrays hold the same values, in any order. Two absent ones
/// are the same; an absent one and a present one aren't.
fn same_set(a: Option<&Value>, b: Option<&Value>) -> bool {
    let set = |v: &Value| -> Option<BTreeSet<String>> {
        Some(v.as_array()?.iter().map(Value::to_string).collect())
    };
    match (a, b) {
        (Some(a), Some(b)) => match (set(a), set(b)) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
        (a, b) => a == b,
    }
}

fn optional_schema(d: &mut Diff, path: &str, a: Option<&Value>, b: Option<&Value>) {
    match (a, b) {
        (Some(a), Some(b)) => schema(d, path, a, b),
        (None, None) => {}
        (Some(a), None) => schema(d, path, a, &empty_like(a)),
        (None, Some(b)) => schema(d, path, &empty_like(b), b),
    }
}

/// An absent `parameters` or `record` reads as the same type with nothing
/// in it, so adding optional parameters to a query that had none is an
/// addition.
fn empty_like(v: &Value) -> Value {
    serde_json::json!({ "type": type_of(v) })
}

fn body(d: &mut Diff, path: &str, a: Option<&Value>, b: Option<&Value>) {
    let (a, b) = match (a, b) {
        (None, None) => return,
        (Some(_), None) => return d.push(path, ChangeKind::RemovedBody),
        (None, Some(_)) => return d.push(path, ChangeKind::AddedBody),
        (Some(a), Some(b)) => (a, b),
    };
    if a.get("encoding") != b.get("encoding") {
        d.push(path, ChangeKind::EncodingChanged);
    }
    let schema_path = join(path, "schema");
    match (a.get("schema"), b.get("schema")) {
        (Some(x), Some(y)) => schema(d, &schema_path, x, y),
        (None, None) => {}
        (Some(_), None) => d.push(&schema_path, ChangeKind::RemovedBody),
        (None, Some(_)) => d.push(&schema_path, ChangeKind::AddedBody),
    }
}

fn error_names(v: &Value) -> BTreeSet<String> {
    v.get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.get("name").and_then(Value::as_str).map(str::to_string))
        .collect()
}

fn object(d: &mut Diff, path: &str, a: &Value, b: &Value) {
    let empty = Map::new();
    let props = |v: &Value| v.get("properties").and_then(Value::as_object).cloned();
    let (pa, pb) = (
        props(a).unwrap_or_else(|| empty.clone()),
        props(b).unwrap_or(empty),
    );
    let (ra, rb) = (strings(a.get("required")), strings(b.get("required")));
    let (na, nb) = (strings(a.get("nullable")), strings(b.get("nullable")));
    for name in keys(&pa, &pb) {
        let at = join(path, &format!("properties.{name}"));
        match (pa.get(&name), pb.get(&name)) {
            (Some(x), Some(y)) => {
                schema(d, &at, x, y);
                match (ra.contains(&name), rb.contains(&name)) {
                    (false, true) => d.push(&at, ChangeKind::BecameRequired),
                    (true, false) => d.push(&at, ChangeKind::BecameOptional),
                    _ => {}
                }
                if na.contains(&name) != nb.contains(&name) {
                    d.push(&at, ChangeKind::NullableChanged);
                }
            }
            (Some(_), None) => d.push(&at, ChangeKind::RemovedProperty),
            (None, Some(_)) if rb.contains(&name) => d.push(&at, ChangeKind::AddedRequiredProperty),
            (None, Some(_)) => d.push(&at, ChangeKind::AddedProperty),
            (None, None) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lexicon(main: Value) -> Value {
        json!({ "lexicon": 1, "id": "com.example.thing", "defs": { "main": main } })
    }

    fn record(properties: Value, required: Value) -> Value {
        lexicon(json!({
            "type": "record", "key": "tid",
            "record": { "type": "object", "properties": properties, "required": required },
        }))
    }

    fn kinds(m: LexiconMatch) -> Vec<(String, ChangeKind)> {
        match m {
            LexiconMatch::Incompatible(changes) => {
                changes.into_iter().map(|c| (c.path, c.kind)).collect()
            }
            other => panic!("expected incompatible, got {other:?}"),
        }
    }

    const P: &str = "defs.main.record.properties";

    #[test]
    fn the_same_document_is_identical_whatever_its_key_order_and_type() {
        let a = record(json!({ "a": { "type": "string" } }), json!([]));
        let mut b = a.clone();
        b["$type"] = json!("com.atproto.lexicon.schema");
        assert_eq!(
            compare(&a, &b),
            LexiconMatch::Compatible(Compatibility::Identical)
        );
    }

    #[test]
    fn descriptions_and_revisions_alone_are_equivalent() {
        let a = record(json!({ "a": { "type": "string" } }), json!([]));
        let mut b = a.clone();
        b["description"] = json!("new words");
        b["revision"] = json!(3);
        b["defs"]["main"]["record"]["properties"]["a"]["description"] = json!("more");
        assert_eq!(
            compare(&a, &b),
            LexiconMatch::Compatible(Compatibility::Equivalent)
        );
    }

    #[test]
    fn a_property_named_description_is_still_a_property() {
        let a = record(json!({}), json!([]));
        let b = record(json!({ "description": { "type": "string" } }), json!([]));
        assert_eq!(
            compare(&a, &b),
            LexiconMatch::Compatible(Compatibility::Extends)
        );
        assert_eq!(
            compare(&b, &a),
            LexiconMatch::Compatible(Compatibility::ExtendedBy)
        );
    }

    #[test]
    fn local_and_full_refs_are_the_same_ref() {
        let with = |r: &str| {
            json!({ "lexicon": 1, "id": "com.example.thing", "defs": {
                "main": { "type": "object", "properties": { "a": { "type": "ref", "ref": r } } },
                "other": { "type": "object", "properties": {} },
            }})
        };
        assert_eq!(
            compare(&with("#other"), &with("com.example.thing#other")),
            LexiconMatch::Compatible(Compatibility::Identical)
        );
        assert_eq!(
            compare(&with("com.example.b#main"), &with("com.example.b")),
            LexiconMatch::Compatible(Compatibility::Identical)
        );
        assert_eq!(
            kinds(compare(&with("#other"), &with("com.example.b"))),
            vec![("defs.main.properties.a".into(), ChangeKind::RefChanged)]
        );
    }

    #[test]
    fn optional_additions_extend() {
        let a = record(json!({ "a": { "type": "string" } }), json!(["a"]));
        let b = record(
            json!({
                "a": { "type": "string", "knownValues": ["x"] },
                "b": { "type": "integer" },
            }),
            json!(["a"]),
        );
        assert_eq!(
            compare(&a, &b),
            LexiconMatch::Compatible(Compatibility::Extends)
        );
        assert_eq!(
            compare(&b, &a),
            LexiconMatch::Compatible(Compatibility::ExtendedBy)
        );
    }

    #[test]
    fn a_new_definition_extends() {
        let a = lexicon(json!({ "type": "token" }));
        let mut b = a.clone();
        b["defs"]["extra"] = json!({ "type": "token" });
        assert_eq!(
            compare(&a, &b),
            LexiconMatch::Compatible(Compatibility::Extends)
        );
    }

    #[test]
    fn required_changes_break_both_ways() {
        let a = record(json!({ "a": { "type": "string" } }), json!([]));
        let b = record(json!({ "a": { "type": "string" } }), json!(["a"]));
        assert_eq!(
            kinds(compare(&a, &b)),
            vec![(format!("{P}.a"), ChangeKind::BecameRequired)]
        );
        assert_eq!(
            kinds(compare(&b, &a)),
            vec![(format!("{P}.a"), ChangeKind::BecameOptional)]
        );
        let c = record(
            json!({ "a": { "type": "string" }, "b": { "type": "string" } }),
            json!(["b"]),
        );
        assert_eq!(
            kinds(compare(&a, &c)),
            vec![(format!("{P}.b"), ChangeKind::AddedRequiredProperty)]
        );
    }

    #[test]
    fn a_removed_property_and_a_type_change_break() {
        let a = record(
            json!({ "a": { "type": "string" }, "b": { "type": "string" } }),
            json!([]),
        );
        let b = record(
            json!({ "a": { "type": "integer" }, "c": { "type": "string" } }),
            json!([]),
        );
        assert_eq!(
            kinds(compare(&a, &b)),
            vec![
                (
                    format!("{P}.a"),
                    ChangeKind::TypeChanged {
                        from: "string".into(),
                        to: "integer".into()
                    }
                ),
                (format!("{P}.b"), ChangeKind::RemovedProperty),
            ]
        );
    }

    #[test]
    fn any_constraint_enum_const_default_or_nullable_change_breaks() {
        let base = json!({ "type": "string", "maxLength": 10, "enum": ["x"], "default": "x" });
        let a = record(json!({ "a": base }), json!([]));
        for (key, value, kind) in [
            (
                "maxLength",
                json!(20),
                ChangeKind::ConstraintChanged {
                    name: "maxLength".into(),
                },
            ),
            (
                "format",
                json!("uri"),
                ChangeKind::ConstraintChanged {
                    name: "format".into(),
                },
            ),
            ("enum", json!(["x", "y"]), ChangeKind::EnumChanged),
            ("const", json!("x"), ChangeKind::ConstChanged),
            ("default", json!("y"), ChangeKind::DefaultChanged),
        ] {
            let mut b = a.clone();
            b["defs"]["main"]["record"]["properties"]["a"][key] = value;
            assert_eq!(
                kinds(compare(&a, &b)),
                vec![(format!("{P}.a"), kind)],
                "{key}"
            );
        }
        let mut b = a.clone();
        b["defs"]["main"]["record"]["nullable"] = json!(["a"]);
        assert_eq!(
            kinds(compare(&a, &b)),
            vec![(format!("{P}.a"), ChangeKind::NullableChanged)]
        );
    }

    #[test]
    fn a_main_definition_where_there_was_none_breaks() {
        let a = json!({ "lexicon": 1, "id": "com.example.thing", "defs": {
            "other": { "type": "token" },
        }});
        let mut b = a.clone();
        b["defs"]["main"] = json!({ "type": "token" });
        assert_eq!(
            kinds(compare(&a, &b)),
            vec![("defs.main".into(), ChangeKind::AddedMainDefinition)]
        );
    }

    #[test]
    fn enum_and_accept_compare_as_sets() {
        let a = record(
            json!({
                "a": { "type": "string", "enum": ["x", "y"] },
                "b": { "type": "blob", "accept": ["image/png", "image/jpeg"] },
            }),
            json!([]),
        );
        let b = record(
            json!({
                "a": { "type": "string", "enum": ["y", "x"] },
                "b": { "type": "blob", "accept": ["image/jpeg", "image/png"] },
            }),
            json!([]),
        );
        assert_eq!(
            compare(&a, &b),
            LexiconMatch::Compatible(Compatibility::Equivalent)
        );
        let mut c = b.clone();
        c["defs"]["main"]["record"]["properties"]["b"]["accept"] = json!(["image/png"]);
        assert_eq!(
            kinds(compare(&a, &c)),
            vec![(
                format!("{P}.b"),
                ChangeKind::ConstraintChanged {
                    name: "accept".into()
                }
            )]
        );
    }

    #[test]
    fn a_new_nullable_optional_property_extends() {
        let a = record(json!({}), json!([]));
        let mut b = record(json!({ "a": { "type": "string" } }), json!([]));
        b["defs"]["main"]["record"]["nullable"] = json!(["a"]);
        assert_eq!(
            compare(&a, &b),
            LexiconMatch::Compatible(Compatibility::Extends)
        );
    }

    #[test]
    fn a_record_key_change_breaks() {
        let a = record(json!({}), json!([]));
        let mut b = a.clone();
        b["defs"]["main"]["key"] = json!("literal:self");
        assert_eq!(
            kinds(compare(&a, &b)),
            vec![("defs.main".into(), ChangeKind::KeyChanged)]
        );
    }

    #[test]
    fn an_open_union_may_grow_but_a_closed_one_may_not() {
        let union = |refs: Value, closed: bool| {
            lexicon(json!({ "type": "object", "properties": {
                "u": { "type": "union", "refs": refs, "closed": closed },
            }}))
        };
        assert_eq!(
            compare(
                &union(json!(["a.b"]), false),
                &union(json!(["a.b", "a.c"]), false)
            ),
            LexiconMatch::Compatible(Compatibility::Extends)
        );
        assert!(matches!(
            compare(
                &union(json!(["a.b"]), true),
                &union(json!(["a.b", "a.c"]), true)
            ),
            LexiconMatch::Incompatible(_)
        ));
        assert_eq!(
            kinds(compare(
                &union(json!(["a.b"]), false),
                &union(json!(["a.b"]), true)
            )),
            vec![("defs.main.properties.u".into(), ChangeKind::ClosedChanged)]
        );
    }

    #[test]
    fn a_query_may_gain_errors_optional_params_and_output_properties() {
        let query = |params: Value, required: Value, errors: Value, out: Value| {
            lexicon(json!({
                "type": "query",
                "parameters": { "type": "params", "properties": params, "required": required },
                "output": { "encoding": "application/json", "schema": { "type": "object", "properties": out } },
                "errors": errors,
            }))
        };
        let a = query(json!({}), json!([]), json!([]), json!({}));
        let b = query(
            json!({ "limit": { "type": "integer" } }),
            json!([]),
            json!([{ "name": "NotFound" }]),
            json!({ "cursor": { "type": "string" } }),
        );
        assert_eq!(
            compare(&a, &b),
            LexiconMatch::Compatible(Compatibility::Extends)
        );
        let c = query(
            json!({ "q": { "type": "string" } }),
            json!(["q"]),
            json!([]),
            json!({}),
        );
        assert_eq!(
            kinds(compare(&a, &c)),
            vec![(
                "defs.main.parameters.properties.q".into(),
                ChangeKind::AddedRequiredProperty
            )]
        );
    }

    #[test]
    fn a_procedure_encoding_change_breaks() {
        let procedure = |encoding: &str| {
            lexicon(json!({ "type": "procedure", "input": { "encoding": encoding } }))
        };
        assert_eq!(
            kinds(compare(&procedure("application/json"), &procedure("*/*"))),
            vec![("defs.main.input".into(), ChangeKind::EncodingChanged)]
        );
    }

    #[test]
    fn changes_in_both_directions_are_incompatible() {
        let a = record(json!({ "a": { "type": "string" } }), json!([]));
        let b = record(json!({ "b": { "type": "string" } }), json!([]));
        assert_eq!(
            kinds(compare(&a, &b)),
            vec![(format!("{P}.a"), ChangeKind::RemovedProperty)]
        );
    }

    #[test]
    fn a_change_serializes_with_its_kind() {
        let change = Change {
            path: "defs.main".into(),
            kind: ChangeKind::ConstraintChanged {
                name: "maxLength".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(change).unwrap(),
            json!({ "path": "defs.main", "kind": "constraint_changed", "name": "maxLength" })
        );
    }
}
