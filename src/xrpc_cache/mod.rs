//! Cached XRPC queries (HAP-172).
//!
//! A query NSID with a cache policy answers from stored responses: fresh
//! ones as they are, stale ones while one refresh job replaces them, and
//! misses by running the query once per key however many requests wait on
//! it. Cached queries always run anonymously, so one answer serves everyone.

mod local;
pub mod policy;
pub mod refresh;
mod serve;
pub mod store;

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub use local::XrpcCaches;
pub use policy::{CachePolicy, CacheSpec, Source};
pub use serve::serve;

/// A query NSID, checked against the NSID grammar.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct Nsid(String);

impl Nsid {
    pub fn parse(nsid: &str) -> Result<Self, String> {
        happyview_nsid::validate_nsid(nsid).map_err(|e| e.to_string())?;
        Ok(Self(nsid.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> serde::Deserialize<'de> for Nsid {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(d)?;
        Nsid::parse(&text).map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for Nsid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A query's parameters after lexicon validation, reduced to the ones its
/// lexicon declares, with object keys in sorted order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheParams(BTreeMap<String, Value>);

impl CacheParams {
    /// The parameters a request was validated to, keeping only those the
    /// lexicon declares so an unknown parameter can't fill the cache.
    pub fn declared(params: &HashMap<String, Value>, schema: Option<&Value>) -> Self {
        let declared = schema
            .and_then(|s| s.get("properties"))
            .and_then(Value::as_object);
        Self(
            params
                .iter()
                .filter(|(name, _)| declared.is_some_and(|d| d.contains_key(name.as_str())))
                .map(|(name, value)| (name.clone(), sorted(value)))
                .collect(),
        )
    }

    /// Validate `params` against `lexicon` as a request's are, then reduce
    /// them as [`CacheParams::declared`] does.
    pub fn validated(
        lexicon: &crate::lexicon::ParsedLexicon,
        params: &Value,
    ) -> Result<Self, crate::error::AppError> {
        let mut map: HashMap<String, Value> = match params {
            Value::Null => HashMap::new(),
            Value::Object(object) => object.clone().into_iter().collect(),
            _ => {
                return Err(crate::error::AppError::BadRequest(
                    "params must be an object".into(),
                ));
            }
        };
        if let Some(schema) = &lexicon.parameters {
            crate::xrpc::coerce_params(&mut map, schema);
            crate::xrpc::validate::params(&mut map, schema)?;
        }
        Ok(Self::declared(&map, lexicon.parameters.as_ref()))
    }

    pub fn from_json(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok().map(Self)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_else(|_| "{}".into())
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone().into_iter().collect())
    }

    pub fn to_map(&self) -> HashMap<String, Value> {
        self.0.clone().into_iter().collect()
    }

    pub fn key(&self) -> CacheKey {
        CacheKey(hex::encode(Sha256::digest(self.to_json().as_bytes())))
    }
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(k, v)| (k.clone(), sorted(v)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// The hash a set of [`CacheParams`] is stored under.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CacheKey(String);

impl CacheKey {
    pub(crate) fn from_stored(key: String) -> Self {
        Self(key)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How a cached query was answered, sent as the `HappyView-Cache` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheStatus {
    Hit,
    Stale,
    Miss,
}

impl CacheStatus {
    pub const HEADER: &'static str = "happyview-cache";

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Stale => "stale",
            Self::Miss => "miss",
        }
    }
}

pub(crate) fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({ "type": "params", "properties": { "a": { "type": "string" }, "b": { "type": "integer" } } })
    }

    #[test]
    fn params_key_ignores_order_and_undeclared_names() {
        let one: HashMap<String, Value> = [("a".into(), json!("x")), ("b".into(), json!(1))].into();
        let two: HashMap<String, Value> = [
            ("b".into(), json!(1)),
            ("junk".into(), json!("y")),
            ("a".into(), json!("x")),
        ]
        .into();
        let schema = schema();
        assert_eq!(
            CacheParams::declared(&one, Some(&schema)).key(),
            CacheParams::declared(&two, Some(&schema)).key()
        );
    }

    #[test]
    fn params_without_a_schema_are_empty() {
        let params: HashMap<String, Value> = [("a".into(), json!("x"))].into();
        assert_eq!(CacheParams::declared(&params, None).to_json(), "{}");
    }

    #[test]
    fn params_round_trip_through_json() {
        let params: HashMap<String, Value> =
            [("b".into(), json!(2)), ("a".into(), json!("x"))].into();
        let schema = schema();
        let declared = CacheParams::declared(&params, Some(&schema));
        assert_eq!(declared.to_json(), r#"{"a":"x","b":2}"#);
        assert_eq!(CacheParams::from_json(&declared.to_json()), Some(declared));
    }

    #[test]
    fn nsids_are_checked() {
        assert!(Nsid::parse("com.example.getThing").is_ok());
        assert!(Nsid::parse("not an nsid").is_err());
    }
}
