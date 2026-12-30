//! `template.toml`, the manifest a template package carries.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;
use std::str::FromStr;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::config::project::{
    Checked, DidRule, NonEmptyRule, NsidRule, Rule, TemplateIdRule, line_col,
};
use crate::project::Diagnostic;

pub const MANIFEST_FILE: &str = "template.toml";

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateManifest {
    pub template: TemplateSection,
    #[serde(default)]
    pub requires: Requires,
    #[serde(default, deserialize_with = "de_variables")]
    pub variables: BTreeMap<String, Variable>,
    #[serde(default)]
    pub clients: Clients,
    #[serde(default, deserialize_with = "de_backfill")]
    pub backfill: BTreeMap<String, BackfillNote>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateSection {
    #[serde(deserialize_with = "de_checked::<_, TemplateIdRule>")]
    pub id: String,
    #[serde(deserialize_with = "de_checked::<_, NonEmptyRule>")]
    pub name: String,
    #[serde(deserialize_with = "de_parsed", serialize_with = "ser_display")]
    pub version: semver::Version,
    #[serde(deserialize_with = "de_checked::<_, NonEmptyRule>")]
    pub license: String,
    /// The HappyView versions the template installs on.
    #[serde(deserialize_with = "de_parsed", serialize_with = "ser_display")]
    pub happyview: semver::VersionReq,
}

/// Plugins the template's scripts load, by plugin id.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Requires {
    #[serde(deserialize_with = "de_requirements")]
    pub interpreters: BTreeMap<String, Requirement>,
    #[serde(deserialize_with = "de_requirements")]
    pub libraries: BTreeMap<String, Requirement>,
}

impl Requires {
    pub fn all(&self) -> impl Iterator<Item = (RequiredKind, &String, &Requirement)> {
        self.interpreters
            .iter()
            .map(|(id, r)| (RequiredKind::Interpreter, id, r))
            .chain(
                self.libraries
                    .iter()
                    .map(|(id, r)| (RequiredKind::Library, id, r)),
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequiredKind {
    Interpreter,
    Library,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    #[serde(deserialize_with = "de_checked::<_, DidRule>")]
    pub did: String,
    #[serde(deserialize_with = "de_parsed", serialize_with = "ser_display")]
    pub version: semver::VersionReq,
}

/// A script variable the install asks for.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    #[serde(deserialize_with = "de_checked::<_, NonEmptyRule>")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Clients {
    #[serde(deserialize_with = "de_scopes")]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackfillNote {
    #[serde(deserialize_with = "de_checked::<_, NonEmptyRule>")]
    pub note: String,
}

struct VariableNameRule;
impl Rule for VariableNameRule {
    fn check(value: &str) -> Result<(), String> {
        let mut chars = value.chars();
        let starts = chars.next().is_some_and(|c| c.is_ascii_uppercase());
        if starts && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
            Ok(())
        } else {
            Err(format!(
                "variable '{value}' must be uppercase letters, digits and '_', starting with a letter"
            ))
        }
    }
}

struct ScopeRule;
impl Rule for ScopeRule {
    fn check(value: &str) -> Result<(), String> {
        if value.is_empty() || value.chars().any(char::is_whitespace) {
            Err(format!("scope '{value}' must be one word"))
        } else {
            Ok(())
        }
    }
}

fn de_checked<'de, D: Deserializer<'de>, R: Rule>(d: D) -> Result<String, D::Error> {
    Checked::<R>::deserialize(d).map(|c| c.0)
}

/// A value parsed from a string inside the visitor, so a failure carries the
/// value's own line.
fn de_parsed<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: fmt::Display,
{
    struct ParsedVisitor<T>(PhantomData<T>);

    impl<T> serde::de::Visitor<'_> for ParsedVisitor<T>
    where
        T: FromStr,
        T::Err: fmt::Display,
    {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string")
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<T, E> {
            value
                .trim()
                .parse()
                .map_err(|e| E::custom(format!("'{value}': {e}")))
        }
    }

    d.deserialize_str(ParsedVisitor(PhantomData))
}

fn ser_display<S: serde::Serializer, T: fmt::Display>(v: &T, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(v)
}

fn de_keyed<'de, D, R, V>(d: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: Deserializer<'de>,
    R: Rule,
    V: Deserialize<'de>,
{
    BTreeMap::<Checked<R>, V>::deserialize(d)
        .map(|map| map.into_iter().map(|(k, v)| (k.0, v)).collect())
}

fn de_requirements<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, Requirement>, D::Error> {
    de_keyed::<D, TemplateIdRule, Requirement>(d)
}

fn de_variables<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Variable>, D::Error> {
    de_keyed::<D, VariableNameRule, Variable>(d)
}

fn de_backfill<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, BackfillNote>, D::Error> {
    de_keyed::<D, NsidRule, BackfillNote>(d)
}

fn de_scopes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Vec::<Checked<ScopeRule>>::deserialize(d)
        .map(|items| items.into_iter().map(|c| c.0).collect())
        .map_err(D::Error::custom)
}

/// Parse a manifest's text, reporting a problem at its line.
pub fn parse(text: &str) -> Result<TemplateManifest, Diagnostic> {
    toml::from_str(text).map_err(|e| {
        let line = e.span().map(|span| line_col(text, span.start).0 as u32);
        Diagnostic::error(Path::new(MANIFEST_FILE), e.message().trim_end()).at_line(line)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
[template]
id = "standard-site"
name = "Standard.site publishing"
version = "1.0.0"
license = "MIT"
happyview = ">=3.0.0-beta.60"

[requires.interpreters]
happyview-lua = { did = "did:plc:mo7vq4jbioxwafy5zkcc3eux", version = ">=0.1.0" }
[requires.libraries]
happyview-record = { did = "did:plc:mo7vq4jbioxwafy5zkcc3eux", version = ">=0.1.0" }

[variables.STANDARD_SITE_SCOPE]
description = "Which accounts to index."
default = "all"
required = true

[clients]
scopes = ["include:site.standard.authFull"]

[backfill."site.standard.document"]
note = "Indexes every document on the network."
"#;

    #[test]
    fn the_design_example_parses() {
        let m = parse(VALID).unwrap();
        assert_eq!(m.template.id, "standard-site");
        assert_eq!(m.template.version, semver::Version::new(1, 0, 0));
        assert!(
            m.template
                .happyview
                .matches(&semver::Version::parse("3.0.0-beta.60").unwrap())
        );
        let required: Vec<_> = m.requires.all().map(|(k, id, _)| (k, id.clone())).collect();
        assert_eq!(
            required,
            [
                (RequiredKind::Interpreter, "happyview-lua".to_string()),
                (RequiredKind::Library, "happyview-record".to_string()),
            ]
        );
        assert!(m.variables["STANDARD_SITE_SCOPE"].required);
        assert_eq!(m.clients.scopes, ["include:site.standard.authFull"]);
        assert!(m.backfill.contains_key("site.standard.document"));
    }

    fn refused(text: &str) -> Diagnostic {
        parse(text).expect_err("the manifest should be refused")
    }

    #[test]
    fn a_bad_version_requirement_names_its_line() {
        let d = refused(&VALID.replace(
            ">=0.1.0\" }\n[requires.libraries]",
            "soon\" }\n[requires.libraries]",
        ));
        assert_eq!(d.path, Path::new(MANIFEST_FILE));
        assert_eq!(d.line, Some(10), "{d}");
        assert!(d.message.contains("'soon'"), "{d}");
        let d = refused(&VALID.replace(">=3.0.0-beta.60", "three"));
        assert_eq!(d.line, Some(7), "{d}");
    }

    #[test]
    fn an_id_outside_the_project_name_shape_is_refused() {
        let d = refused(&VALID.replace("\"standard-site\"", "\"Standard Site\""));
        assert_eq!(d.line, Some(3), "{d}");
        assert!(d.message.contains("template id"), "{d}");
    }

    #[test]
    fn unknown_keys_and_bad_names_are_refused() {
        assert!(
            refused(&format!("{VALID}\n[extra]\n"))
                .message
                .contains("extra")
        );
        assert!(
            refused(&VALID.replace("STANDARD_SITE_SCOPE", "scope"))
                .message
                .contains("uppercase")
        );
        assert!(
            refused(&VALID.replace(
                "did:plc:mo7vq4jbioxwafy5zkcc3eux\", version = \">=0.1.0\" }\n[requires.libraries]",
                "nope\", version = \">=0.1.0\" }\n[requires.libraries]"
            ))
            .message
            .contains("invalid DID")
        );
        assert!(
            refused(&VALID.replace("\"include:site.standard.authFull\"", "\"two words\""))
                .message
                .contains("one word")
        );
    }

    #[test]
    fn a_version_that_is_not_semver_is_refused() {
        let d = refused(&VALID.replace("version = \"1.0.0\"", "version = \"1.0\""));
        assert_eq!(d.line, Some(5), "{d}");
    }
}
