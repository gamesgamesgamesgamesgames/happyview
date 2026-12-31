//! A template merged into a project's files, upgraded in place, or taken out
//! again. Pure: the same code runs against a local directory and against a
//! deployed bundle.
//!
//! Files merge whole: each is compared across the installed package (the
//! base), the project, and the new package. `happyview.toml` merges one key
//! at a time, and a key the operator changed is theirs.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::project::{InstalledTemplate, PROJECT_FILE};
use crate::lexicon::compat::{self, Change, Compatibility, LexiconMatch};
use crate::project::deploy::drift::Files;

use super::imports::{self, RewrittenImports};
use super::package::{Package, lexicon_id};

/// How a conflict is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// The project's copy stays, and the template stops tracking it.
    Keep,
    /// The template's copy replaces the project's.
    Replace,
    /// The file goes.
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Added,
    Updated,
    Removed,
    /// Already in the project as the template has it; tracked from now on.
    Adopted,
    /// Another installed template has the same file; both track it.
    Shared,
    /// The operator's copy stays as it is.
    Kept,
    /// Kept against the template, which no longer tracks it.
    Detached,
    /// Written with conflict markers for the operator to finish.
    Marked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    pub path: String,
    pub action: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictReason {
    /// The project has a different file at the template's path.
    Differs,
    /// Another installed template has a different file at this path.
    OtherTemplate,
    /// The operator and the new version both changed the file.
    ChangedOnBoth,
    /// The operator changed a file the new version removes.
    ChangedButRemoved,
    /// The operator removed a file the new version changes.
    RemovedButChanged,
    /// Removing the template would take a file the operator changed.
    ChangedOnRemove,
    /// Removing the template would take a lexicon; records stay either way.
    LexiconOnRemove,
    /// The instance has a dashboard lexicon with this id, which the
    /// template's file would answer in place of.
    ManualLexicon,
    /// The lexicon's authority publishes it here; a template can't bundle it.
    NetworkLexicon,
    /// The instance has a dashboard script for this trigger, which the
    /// template's file would answer in place of.
    ManualScript,
}

/// What the instance already holds at a path the project leaves empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occupied {
    pub reason: ConflictReason,
    pub changes: Vec<Change>,
    pub choices: Vec<Resolution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Conflict {
    pub path: String,
    pub reason: ConflictReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_template: Option<String>,
    /// For a lexicon, what the template's copy changes from the project's.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
    pub choices: Vec<Resolution>,
}

impl Conflict {
    /// The conflict in a sentence fragment.
    pub fn why(&self) -> String {
        match self.reason {
            ConflictReason::Differs => "the project has a different file here".into(),
            ConflictReason::OtherTemplate => format!(
                "template '{}' has a different file here",
                self.other_template.as_deref().unwrap_or_default()
            ),
            ConflictReason::ChangedOnBoth => "changed here and in the new version".into(),
            ConflictReason::ChangedButRemoved => {
                "changed here, and the new version removes it".into()
            }
            ConflictReason::RemovedButChanged => {
                "removed here, and the new version changes it".into()
            }
            ConflictReason::ChangedOnRemove => "changed since it was installed".into(),
            ConflictReason::LexiconOnRemove => "a lexicon; its records stay either way".into(),
            ConflictReason::ManualLexicon => {
                "the instance has a dashboard lexicon with this id, which this file would answer in place of".into()
            }
            ConflictReason::NetworkLexicon => {
                "its authority publishes this lexicon here, so the template can't bundle it".into()
            }
            ConflictReason::ManualScript => {
                "the instance has a dashboard script for this trigger, which this file would answer in place of".into()
            }
        }
    }
}

/// A lexicon whose new version breaks the installed one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Breaking {
    pub nsid: String,
    pub changes: Vec<Change>,
}

/// Where a package came from, as `[templates]` records it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Source {
    pub did: Option<String>,
    pub name: Option<String>,
    pub channel: Option<String>,
    pub cid: Option<String>,
    pub url: Option<String>,
}

/// What the other installed templates track.
#[derive(Debug, Clone, Default)]
pub struct Others {
    /// Each file another template tracks, with that template's copy.
    pub files: BTreeMap<String, (String, Vec<u8>)>,
    /// Each network lexicon another template declares, with that template.
    pub network: BTreeMap<String, String>,
    /// Each labeler another template subscribes to, with that template.
    pub labels: BTreeMap<String, String>,
    /// Other templates whose package couldn't be read. A removal keeps each
    /// file it would delete, since one of them may track it.
    pub unreadable: BTreeSet<String>,
}

impl Others {
    /// Another template known only by its `[templates]` entry.
    pub fn add_unreadable(&mut self, id: &str, entry: &InstalledTemplate) {
        self.unreadable.insert(id.to_string());
        declare(&mut self.network, id, &entry.network_lexicons);
        declare(&mut self.labels, id, &entry.labels);
    }

    pub fn add(&mut self, id: &str, entry: &InstalledTemplate, package: &Package) {
        for (path, bytes) in &package.files {
            if !entry.detached.contains(path) {
                self.files
                    .entry(path.clone())
                    .or_insert_with(|| (id.to_string(), bytes.clone()));
            }
        }
        let config = &package.fragment_config;
        declare(&mut self.network, id, &config.network_lexicons.include);
        declare(&mut self.labels, id, &config.labels.subscribe);
    }
}

fn declare(into: &mut BTreeMap<String, String>, id: &str, members: &[String]) {
    for member in members {
        into.entry(member.clone()).or_insert_with(|| id.to_string());
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    /// The project's files after the change.
    pub files: Files,
    pub changes: Vec<FileChange>,
    /// Conflicts no resolution settles. A plan with any is not applied,
    /// unless they were written with markers.
    pub conflicts: Vec<Conflict>,
    pub breaking: Vec<Breaking>,
    pub network_added: Vec<String>,
    pub network_removed: Vec<String>,
    /// `happyview.toml` settings whose operator value stays over the
    /// template's.
    pub settings_kept: Vec<String>,
    /// The template files whose `@/` imports were made relative, for a
    /// project that opted out of the default alias.
    pub rewritten: Vec<RewrittenImports>,
    /// The `[templates]` entry written; `None` after a removal.
    pub entry: Option<InstalledTemplate>,
}

impl Plan {
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MergeError {
    #[error("happyview.toml could not be read to merge into: {0}")]
    ProjectToml(String),
    #[error("'{0}' is already installed; upgrade it instead")]
    AlreadyInstalled(String),
    #[error("'{0}' is not installed")]
    NotInstalled(String),
    #[error("the installed package is '{found}', not '{expected}'")]
    WrongBase { expected: String, found: String },
    #[error("the new package is '{found}', not '{expected}'")]
    WrongPackage { expected: String, found: String },
    #[error("{path}: '{resolution:?}' doesn't settle this; choose one of {choices:?}")]
    BadResolution {
        path: String,
        resolution: Resolution,
        choices: Vec<Resolution>,
    },
}

/// How unsettled text conflicts are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Markers {
    /// Reported, and the plan isn't applied.
    Refuse,
    /// Written into the file, Git style, for the operator to finish.
    Write,
}

pub struct Options<'a> {
    pub resolutions: &'a BTreeMap<String, Resolution>,
    pub markers: Markers,
    /// Paths the instance holds outside the project, by path.
    pub occupied: &'a BTreeMap<String, Occupied>,
}

static NOTHING_OCCUPIED: BTreeMap<String, Occupied> = BTreeMap::new();

impl<'a> Options<'a> {
    pub fn new(resolutions: &'a BTreeMap<String, Resolution>, markers: Markers) -> Self {
        Self {
            resolutions,
            markers,
            occupied: &NOTHING_OCCUPIED,
        }
    }
}

struct Builder<'a> {
    files: Files,
    changes: Vec<FileChange>,
    conflicts: Vec<Conflict>,
    detached: BTreeSet<String>,
    opts: &'a Options<'a>,
    label: String,
}

impl<'a> Builder<'a> {
    fn new(project: &Files, opts: &'a Options<'a>, label: String, detached: &[String]) -> Self {
        Self {
            files: project.clone(),
            changes: Vec::new(),
            conflicts: Vec::new(),
            detached: detached.iter().cloned().collect(),
            opts,
            label,
        }
    }

    fn change(&mut self, path: &str, action: Action) {
        self.changes.push(FileChange {
            path: path.to_string(),
            action,
        });
    }

    fn write(&mut self, path: &str, bytes: &[u8], action: Action) {
        self.files.insert(path.to_string(), bytes.to_vec());
        self.change(path, action);
    }

    fn remove(&mut self, path: &str) {
        if self.files.remove(path).is_some() {
            self.change(path, Action::Removed);
        }
    }

    /// Write a file the project doesn't have, unless the instance holds
    /// something there that needs a choice first.
    fn add_new(&mut self, path: &str, bytes: &[u8]) -> Result<(), MergeError> {
        let Some(occupied) = self.opts.occupied.get(path).cloned() else {
            self.write(path, bytes, Action::Added);
            return Ok(());
        };
        self.conflict(
            Conflict {
                path: path.to_string(),
                reason: occupied.reason,
                other_template: None,
                changes: occupied.changes,
                choices: occupied.choices,
            },
            None,
            |b, r| match r {
                Resolution::Replace => b.write(path, bytes, Action::Added),
                _ => b.detach(path),
            },
        )
    }

    fn detach(&mut self, path: &str) {
        self.detached.insert(path.to_string());
        self.change(path, Action::Detached);
    }

    /// Settle a conflict with the caller's resolution, or mark it, or record
    /// it as unsettled. `apply` takes the chosen resolution.
    fn conflict(
        &mut self,
        conflict: Conflict,
        marked: Option<Sides<'_>>,
        apply: impl FnOnce(&mut Self, Resolution),
    ) -> Result<(), MergeError> {
        if let Some(&resolution) = self.opts.resolutions.get(&conflict.path) {
            if !conflict.choices.contains(&resolution) {
                return Err(MergeError::BadResolution {
                    path: conflict.path,
                    resolution,
                    choices: conflict.choices,
                });
            }
            apply(self, resolution);
            return Ok(());
        }
        if self.opts.markers == Markers::Write
            && let Some((ours, base, theirs)) = marked
            && let Some(text) = merge_text(base, ours, theirs, &self.label)
        {
            let path = conflict.path.clone();
            let action = if text.conflicted {
                Action::Marked
            } else {
                Action::Updated
            };
            self.write(&path, text.text.as_bytes(), action);
            return Ok(());
        }
        self.conflicts.push(conflict);
        Ok(())
    }
}

/// The project's copy, the base's, and the template's, for a line merge.
type Sides<'s> = (&'s [u8], Option<&'s [u8]>, &'s [u8]);

struct Merged {
    text: String,
    conflicted: bool,
}

/// A line merge of three texts, or `None` when any isn't UTF-8.
fn merge_text(base: Option<&[u8]>, ours: &[u8], theirs: &[u8], label: &str) -> Option<Merged> {
    let base = std::str::from_utf8(base.unwrap_or_default()).ok()?;
    let ours = std::str::from_utf8(ours).ok()?;
    let theirs = std::str::from_utf8(theirs).ok()?;
    let mut options = diffy::MergeOptions::new();
    options.set_conflict_style(diffy::ConflictStyle::Merge);
    Some(match options.merge(base, ours, theirs) {
        Ok(text) => Merged {
            text,
            conflicted: false,
        },
        Err(text) => Merged {
            text: text
                .replace("<<<<<<< ours", "<<<<<<< project")
                .replace(">>>>>>> theirs", &format!(">>>>>>> {label}")),
            conflicted: true,
        },
    })
}

fn is_lexicon(path: &str) -> bool {
    lexicon_id(path).is_some()
}

fn json(bytes: &[u8]) -> Option<serde_json::Value> {
    serde_json::from_slice(bytes).ok()
}

/// How a template's file stands against the project's at the same path:
/// the same (counting equivalent lexicons), or what differs.
fn compare(path: &str, project: &[u8], template: &[u8]) -> Result<(), Vec<Change>> {
    if project == template {
        return Ok(());
    }
    if is_lexicon(path)
        && let (Some(a), Some(b)) = (json(project), json(template))
    {
        return match compat::compare(&a, &b) {
            LexiconMatch::Compatible(Compatibility::Identical | Compatibility::Equivalent) => {
                Ok(())
            }
            _ => Err(compat::changes(&a, &b)),
        };
    }
    Err(Vec::new())
}

fn label(package: &Package) -> String {
    format!(
        "template {} {}",
        package.manifest.template.id, package.manifest.template.version
    )
}

/// A file the project has outside this template may belong to a template
/// whose package couldn't be read, so it is replaced only when none is.
fn differs_choices(others: &Others) -> Vec<Resolution> {
    if others.unreadable.is_empty() {
        vec![Resolution::Keep, Resolution::Replace]
    } else {
        vec![Resolution::Keep]
    }
}

fn entry_for(package: &Package, source: &Source, detached: BTreeSet<String>) -> InstalledTemplate {
    InstalledTemplate {
        did: source.did.clone(),
        name: source.name.clone(),
        version: package.manifest.template.version.to_string(),
        channel: source.channel.clone(),
        cid: source.cid.clone(),
        url: source.url.clone(),
        sha256: package.sha256.clone(),
        detached: detached.into_iter().collect(),
        ..InstalledTemplate::default()
    }
}

/// Install `package` into `project`.
pub fn add(
    project: &Files,
    package: &Package,
    source: &Source,
    others: &Others,
    opts: &Options<'_>,
) -> Result<Plan, MergeError> {
    let id = package.id().to_string();
    let mut toml = Toml::read(project)?;
    if toml.installed(&id).is_some() {
        return Err(MergeError::AlreadyInstalled(id));
    }
    let (package, rewritten) = for_project(project, package);
    let package = &package;
    let others = &others_as_installed(project, others);
    let mut b = Builder::new(project, opts, label(package), &[]);
    for (path, theirs) in &package.files {
        if let Some((other, shared)) = others.files.get(path) {
            match compare(path, shared, theirs) {
                Ok(()) => b.change(path, Action::Shared),
                Err(changes) => b.conflict(
                    Conflict {
                        path: path.clone(),
                        reason: ConflictReason::OtherTemplate,
                        other_template: Some(other.clone()),
                        changes,
                        choices: vec![Resolution::Keep],
                    },
                    None,
                    |b, _| b.detach(path),
                )?,
            }
            continue;
        }
        match project.get(path) {
            None => b.add_new(path, theirs)?,
            Some(ours) => match compare(path, ours, theirs) {
                Ok(()) => b.change(path, Action::Adopted),
                Err(changes) => {
                    let ours = ours.clone();
                    b.conflict(
                        Conflict {
                            path: path.clone(),
                            reason: ConflictReason::Differs,
                            other_template: None,
                            changes,
                            choices: differs_choices(others),
                        },
                        Some((&ours, None, theirs)),
                        |b, r| match r {
                            Resolution::Replace => b.write(path, theirs, Action::Updated),
                            _ => b.detach(path),
                        },
                    )?
                }
            },
        }
    }

    let empty = Toml::empty();
    let fragment = Toml::parse(&package.fragment)?;
    let merged = toml.merge_fragment(
        &empty,
        Some(&fragment),
        Scope {
            others,
            owned: &Owned::default(),
            keep: &BTreeSet::new(),
        },
    );
    drop_unserved_settings(&mut toml, package, &b.files);
    let mut entry = entry_for(package, source, std::mem::take(&mut b.detached));
    merged.owned.record(&mut entry);
    toml.set_installed(&id, &entry);
    keep_default_alias(&mut b, package);
    let mut plan = finish(b, toml, merged, Vec::new(), Some(entry));
    plan.rewritten = written(&plan, package, rewritten);
    Ok(plan)
}

/// Upgrade the installed `base` to `package`.
pub fn upgrade(
    project: &Files,
    base: &Package,
    package: &Package,
    source: &Source,
    others: &Others,
    opts: &Options<'_>,
) -> Result<Plan, MergeError> {
    let id = package.id().to_string();
    let mut toml = Toml::read(project)?;
    let installed = toml
        .installed(&id)
        .ok_or_else(|| MergeError::NotInstalled(id.clone()))?;
    if base.id() != id {
        return Err(MergeError::WrongBase {
            expected: id,
            found: base.id().into(),
        });
    }
    if installed.sha256 != base.sha256 {
        return Err(MergeError::WrongBase {
            expected: format!("{id} ({})", installed.sha256),
            found: format!("{} ({})", base.id(), base.sha256),
        });
    }
    let base = &imports::as_installed(project, base);
    let (package, rewritten) = for_project(project, package);
    let package = &package;
    let others = &others_as_installed(project, others);
    let mut b = Builder::new(project, opts, label(package), &installed.detached);
    let paths: BTreeSet<&String> = base.files.keys().chain(package.files.keys()).collect();
    let mut breaking = Vec::new();
    for path in paths {
        if b.detached.contains(path) {
            continue;
        }
        let before = base.files.get(path);
        let after = package.files.get(path);
        if before == after {
            continue;
        }
        let ours = project.get(path).cloned();
        if let (true, Some(before), Some(after)) = (is_lexicon(path), before, after)
            && let (Some(a), Some(z)) = (json(before), json(after))
            && let LexiconMatch::Incompatible(changes) = compat::compare(&a, &z)
        {
            breaking.push(Breaking {
                nsid: lexicon_id(path).unwrap_or_default(),
                changes,
            });
        }
        match (before, after) {
            (None, Some(after)) if others.files.contains_key(path) && ours.is_some() => {
                let other = &others.files[path].0;
                match compare(path, ours.as_deref().unwrap_or_default(), after) {
                    Ok(()) => b.change(path, Action::Shared),
                    Err(changes) => b.conflict(
                        Conflict {
                            path: path.clone(),
                            reason: ConflictReason::OtherTemplate,
                            other_template: Some(other.clone()),
                            changes,
                            choices: vec![Resolution::Keep],
                        },
                        None,
                        |b, _| b.detach(path),
                    )?,
                }
            }
            (None, Some(after)) => match &ours {
                None => b.add_new(path, after)?,
                Some(ours) => match compare(path, ours, after) {
                    Ok(()) => b.change(path, Action::Adopted),
                    Err(changes) => {
                        let ours = ours.clone();
                        b.conflict(
                            Conflict {
                                path: path.clone(),
                                reason: ConflictReason::Differs,
                                other_template: None,
                                changes,
                                choices: differs_choices(others),
                            },
                            Some((&ours, None, after)),
                            |b, r| match r {
                                Resolution::Replace => b.write(path, after, Action::Updated),
                                _ => b.detach(path),
                            },
                        )?
                    }
                },
            },
            (Some(before), after) => {
                let untouched = ours.as_deref() == Some(before.as_slice());
                match (untouched, after) {
                    (true, Some(after)) => b.write(path, after, Action::Updated),
                    (true, None) => {
                        if others.files.contains_key(path) {
                            b.change(path, Action::Shared);
                        } else {
                            b.remove(path);
                        }
                    }
                    (false, Some(after)) => {
                        let (reason, changes) = match &ours {
                            Some(ours) => (
                                ConflictReason::ChangedOnBoth,
                                compare(path, ours, after).err().unwrap_or_default(),
                            ),
                            None => (ConflictReason::RemovedButChanged, Vec::new()),
                        };
                        let marked = ours.clone();
                        b.conflict(
                            Conflict {
                                path: path.clone(),
                                reason,
                                other_template: None,
                                changes,
                                choices: vec![Resolution::Keep, Resolution::Replace],
                            },
                            marked
                                .as_deref()
                                .map(|o| (o, Some(before.as_slice()), after.as_slice())),
                            |b, r| match r {
                                Resolution::Replace => b.write(path, after, Action::Updated),
                                _ => b.detach(path),
                            },
                        )?
                    }
                    (false, None) => {
                        if ours.is_none() {
                            continue;
                        }
                        b.conflict(
                            Conflict {
                                path: path.clone(),
                                reason: ConflictReason::ChangedButRemoved,
                                other_template: None,
                                changes: Vec::new(),
                                choices: vec![Resolution::Keep, Resolution::Remove],
                            },
                            None,
                            |b, r| match r {
                                Resolution::Remove => b.remove(path),
                                _ => b.detach(path),
                            },
                        )?
                    }
                }
            }
            (None, None) => {}
        }
    }

    let base_fragment = Toml::parse(&base.fragment)?;
    let fragment = Toml::parse(&package.fragment)?;
    let merged = toml.merge_fragment(
        &base_fragment,
        Some(&fragment),
        Scope {
            others,
            owned: &Owned::of(&installed),
            keep: &BTreeSet::new(),
        },
    );
    drop_unserved_settings(&mut toml, package, &b.files);
    let mut entry = entry_for(package, source, std::mem::take(&mut b.detached));
    if source == &Source::default() {
        entry.did = installed.did.clone();
        entry.name = installed.name.clone();
        entry.channel = installed.channel.clone();
        entry.url = installed.url.clone();
    }
    merged.owned.record(&mut entry);
    toml.set_installed(&id, &entry);
    keep_default_alias(&mut b, package);
    let mut plan = finish(b, toml, merged, breaking, Some(entry));
    plan.rewritten = written(&plan, package, rewritten);
    Ok(plan)
}

/// Take the installed `base` out of `project`. With `keep_files`, every file
/// stays as an ordinary project file.
pub fn remove(
    project: &Files,
    base: &Package,
    others: &Others,
    keep_files: bool,
    opts: &Options<'_>,
) -> Result<Plan, MergeError> {
    let id = base.id().to_string();
    let mut toml = Toml::read(project)?;
    let installed = toml
        .installed(&id)
        .ok_or_else(|| MergeError::NotInstalled(id.clone()))?;
    let base = &imports::as_installed(project, base);
    let others = &others_as_installed(project, others);
    let mut b = Builder::new(project, opts, label(base), &installed.detached);
    for (path, before) in &base.files {
        if b.detached.contains(path) || !project.contains_key(path) {
            continue;
        }
        if others.files.contains_key(path) {
            b.change(path, Action::Shared);
            continue;
        }
        if keep_files || !others.unreadable.is_empty() {
            b.change(path, Action::Kept);
            continue;
        }
        let changed = project.get(path) != Some(before);
        if !changed && !is_lexicon(path) {
            b.remove(path);
            continue;
        }
        let reason = if changed {
            ConflictReason::ChangedOnRemove
        } else {
            ConflictReason::LexiconOnRemove
        };
        b.conflict(
            Conflict {
                path: path.clone(),
                reason,
                other_template: None,
                changes: Vec::new(),
                choices: vec![Resolution::Keep, Resolution::Remove],
            },
            None,
            |b, r| match r {
                Resolution::Remove => b.remove(path),
                _ => b.change(path, Action::Kept),
            },
        )?;
    }
    let removed_lexicons: Vec<String> = b
        .changes
        .iter()
        .filter(|c| c.action == Action::Removed)
        .filter_map(|c| lexicon_id(&c.path))
        .collect();
    let kept_lexicons: BTreeSet<(String, String)> = b
        .changes
        .iter()
        .filter(|c| matches!(c.action, Action::Kept | Action::Shared))
        .filter_map(|c| lexicon_id(&c.path))
        .chain(installed.detached.iter().filter_map(|p| lexicon_id(p)))
        .map(|nsid| ("lexicons".to_string(), nsid))
        .collect();
    let base_fragment = Toml::parse(&base.fragment)?;
    let merged = if keep_files {
        Fragment::default()
    } else {
        toml.merge_fragment(
            &base_fragment,
            None,
            Scope {
                others,
                owned: &Owned::of(&installed),
                keep: &kept_lexicons,
            },
        )
    };
    for nsid in removed_lexicons {
        toml.remove_table("lexicons", &nsid);
    }
    toml.remove_installed(&id);
    b.detached.clear();
    Ok(finish(b, toml, merged, Vec::new(), None))
}

/// A bundled lexicon the project doesn't end up with (kept as a dashboard
/// or network row instead) can't take the fragment's settings for it.
fn drop_unserved_settings(toml: &mut Toml, package: &Package, files: &Files) {
    let served: BTreeSet<String> = files.keys().filter_map(|p| lexicon_id(p)).collect();
    let network: BTreeSet<String> = toml
        .members("network_lexicons", "include")
        .into_iter()
        .collect();
    for nsid in package.bundled_lexicons() {
        if !served.contains(&nsid) && !network.contains(&nsid) {
            toml.remove_table("lexicons", &nsid);
        }
    }
}

/// The `@/*` alias added to a config whose own `paths` lack it, when the
/// template imports through it.
fn keep_default_alias(b: &mut Builder<'_>, package: &Package) {
    if let Some(path) = super::aliases::add_default(&mut b.files, &package.files) {
        b.change(&path, Action::Updated);
    }
}

fn finish(
    mut b: Builder<'_>,
    toml: Toml,
    merged: Fragment,
    breaking: Vec<Breaking>,
    entry: Option<InstalledTemplate>,
) -> Plan {
    if toml.changed {
        b.files
            .insert(PROJECT_FILE.to_string(), toml.render().into_bytes());
    }
    Plan {
        files: b.files,
        changes: b.changes,
        conflicts: b.conflicts,
        breaking,
        network_added: merged.network_added,
        network_removed: merged.network_removed,
        settings_kept: merged.kept,
        rewritten: Vec::new(),
        entry,
    }
}

/// `package` as it installs into `project`, its `@/` imports relative when
/// the project opted out of the default alias.
fn for_project(project: &Files, package: &Package) -> (Package, Vec<RewrittenImports>) {
    if imports::needed(project, package) {
        imports::relative(package)
    } else {
        (package.clone(), Vec::new())
    }
}

/// The rewrites this plan writes into the project.
fn written(
    plan: &Plan,
    package: &Package,
    rewritten: Vec<RewrittenImports>,
) -> Vec<RewrittenImports> {
    rewritten
        .into_iter()
        .filter(|r| {
            plan.changes.iter().any(|c| {
                c.path == r.path
                    && matches!(c.action, Action::Added | Action::Updated | Action::Adopted)
            }) && plan.files.get(&r.path) == package.files.get(&r.path)
        })
        .collect()
}

/// `others` with each file the project holds rewritten taken in that form.
fn others_as_installed(project: &Files, others: &Others) -> Others {
    let mut out = others.clone();
    for (path, (_, bytes)) in out.files.iter_mut() {
        if let Some(text) = imports::installed_form(project, path, bytes) {
            *bytes = text;
        }
    }
    out
}

/// Set `[lexicons."<nsid>"] backfill` in `files`' happyview.toml.
pub fn set_backfill(files: &mut Files, nsid: &str, on: bool) -> Result<(), MergeError> {
    let mut toml = Toml::read(files)?;
    let leaf = (
        "lexicons".to_string(),
        nsid.to_string(),
        "backfill".to_string(),
    );
    toml.set(&leaf, &toml_edit::value(on));
    files.insert(PROJECT_FILE.to_string(), toml.render().into_bytes());
    Ok(())
}

/// Name a plugin under `[interpreters]` or `[libraries]` in `files`'
/// happyview.toml, unless the project already names it.
pub fn name_plugin(
    files: &mut Files,
    table: &str,
    key: &str,
    did: &str,
    name: &str,
    version: &str,
) -> Result<bool, MergeError> {
    let mut toml = Toml::read(files)?;
    let named = toml
        .doc
        .get(table)
        .and_then(|t| t.as_table_like())
        .is_some_and(|t| {
            t.get(key).is_some()
                || t.iter().any(|(_, v)| {
                    v.as_table_like()
                        .and_then(|e| e.get("name"))
                        .and_then(|n| n.as_str())
                        == Some(name)
                })
        });
    if named {
        return Ok(false);
    }
    let mut entry = toml_edit::InlineTable::new();
    entry.insert("did", did.into());
    entry.insert("name", name.into());
    entry.insert("version", version.into());
    let outer = toml.doc.as_table_mut().entry(table).or_insert_with(|| {
        let mut t = toml_edit::Table::new();
        t.decor_mut().set_prefix("\n");
        toml_edit::Item::Table(t)
    });
    if let Some(outer) = outer.as_table_like_mut() {
        outer.insert(key, toml_edit::value(entry));
    }
    files.insert(PROJECT_FILE.to_string(), toml.render().into_bytes());
    Ok(true)
}

/// The tables of a fragment whose entries merge field by field.
const KEYED: &[&str] = &["lexicons", "scripts", "jobs", "caches"];
/// The lists of a fragment that merge as sets.
const SETS: &[(&str, &str)] = &[("network_lexicons", "include"), ("labels", "subscribe")];

/// A `happyview.toml`, edited in place so its comments and layout survive.
struct Toml {
    doc: toml_edit::DocumentMut,
    changed: bool,
    header: String,
}

/// One setting a fragment makes: `[table."key"] field`.
type Leaf = (String, String, String);

impl Toml {
    fn empty() -> Self {
        Self {
            doc: toml_edit::DocumentMut::new(),
            changed: false,
            header: String::new(),
        }
    }

    fn parse(text: &str) -> Result<Self, MergeError> {
        let doc: toml_edit::DocumentMut = text
            .parse()
            .map_err(|e: toml_edit::TomlError| MergeError::ProjectToml(e.to_string()))?;
        Ok(Self {
            doc,
            changed: false,
            header: header(text),
        })
    }

    fn read(files: &Files) -> Result<Self, MergeError> {
        let text = files
            .get(PROJECT_FILE)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        Self::parse(&text)
    }

    fn installed(&self, id: &str) -> Option<InstalledTemplate> {
        let item = self.doc.get("templates")?.as_table_like()?.get(id)?;
        let text = match item {
            toml_edit::Item::Table(t) => t.to_string(),
            toml_edit::Item::Value(toml_edit::Value::InlineTable(t)) => {
                t.clone().into_table().to_string()
            }
            _ => return None,
        };
        toml::from_str(&text).ok()
    }

    fn set_installed(&mut self, id: &str, entry: &InstalledTemplate) {
        let mut table = toml_edit::Table::new();
        let strings = [
            ("did", entry.did.as_deref()),
            ("name", entry.name.as_deref()),
            ("version", Some(entry.version.as_str())),
            ("channel", entry.channel.as_deref()),
            ("cid", entry.cid.as_deref()),
            ("url", entry.url.as_deref()),
            ("sha256", Some(entry.sha256.as_str())),
        ];
        for (key, value) in strings {
            if let Some(value) = value {
                table.insert(key, toml_edit::value(value));
            }
        }
        for (key, list) in [
            ("network_lexicons", &entry.network_lexicons),
            ("labels", &entry.labels),
            ("detached", &entry.detached),
        ] {
            if !list.is_empty() {
                let list: toml_edit::Array = list.iter().map(String::as_str).collect();
                table.insert(key, toml_edit::value(list));
            }
        }
        table.decor_mut().set_prefix("\n");
        let root = self.doc.as_table_mut();
        let outer = root.entry("templates").or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            toml_edit::Item::Table(t)
        });
        if let Some(outer) = outer.as_table_mut() {
            match outer.get_mut(id).and_then(|i| i.as_table_mut()) {
                Some(existing) => {
                    let decor = existing.decor().clone();
                    *existing = table;
                    *existing.decor_mut() = decor;
                }
                None => {
                    outer.insert(id, toml_edit::Item::Table(table));
                }
            }
        }
        self.changed = true;
    }

    /// Record `member` of `table` as added by the installed template `id`,
    /// so it goes when that template does.
    fn hand_over(&mut self, id: &str, table: &str, member: &str) {
        let Some(entry) = self
            .doc
            .get_mut("templates")
            .and_then(|t| t.as_table_like_mut())
            .and_then(|t| t.get_mut(id))
            .and_then(|e| e.as_table_like_mut())
        else {
            return;
        };
        let list = entry
            .entry(table)
            .or_insert_with(|| toml_edit::value(toml_edit::Array::new()));
        if let Some(list) = list.as_array_mut()
            && !list.iter().any(|m| m.as_str() == Some(member))
        {
            list.push(member);
            self.changed = true;
        }
    }

    fn remove_installed(&mut self, id: &str) {
        if self.remove_table("templates", id)
            && let Some(t) = self.doc.get("templates").and_then(|t| t.as_table_like())
            && t.is_empty()
        {
            self.doc.as_table_mut().remove("templates");
        }
    }

    fn remove_table(&mut self, table: &str, id: &str) -> bool {
        let removed = self
            .doc
            .as_table_mut()
            .get_mut(table)
            .and_then(|t| t.as_table_like_mut())
            .is_some_and(|t| t.remove(id).is_some());
        self.changed |= removed;
        removed
    }

    fn leaves(&self) -> BTreeMap<Leaf, toml::Value> {
        let mut out = BTreeMap::new();
        for table in KEYED {
            let Some(outer) = self.doc.get(table).and_then(|t| t.as_table_like()) else {
                continue;
            };
            for (key, inner) in outer.iter() {
                let Some(inner) = inner.as_table_like() else {
                    continue;
                };
                for (field, item) in inner.iter() {
                    if let Some(value) = plain(item) {
                        out.insert(
                            (table.to_string(), key.to_string(), field.to_string()),
                            value,
                        );
                    }
                }
            }
        }
        out
    }

    fn members(&self, table: &str, key: &str) -> Vec<String> {
        self.doc
            .get(table)
            .and_then(|t| t.as_table_like())
            .and_then(|t| t.get(key))
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn item(&self, (table, key, field): &Leaf) -> Option<&toml_edit::Item> {
        self.doc
            .get(table)?
            .as_table_like()?
            .get(key)?
            .as_table_like()?
            .get(field)
    }

    fn set(&mut self, (table, key, field): &Leaf, item: &toml_edit::Item) {
        self.changed = true;
        let root = self.doc.as_table_mut();
        let outer = root.entry(table).or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            toml_edit::Item::Table(t)
        });
        let Some(outer) = outer.as_table_like_mut() else {
            return;
        };
        let inner = outer.entry(key).or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.decor_mut().set_prefix("\n");
            toml_edit::Item::Table(t)
        });
        let Some(inner) = inner.as_table_like_mut() else {
            return;
        };
        let mut item = item.clone();
        if let toml_edit::Item::Value(v) = &mut item {
            v.decor_mut().clear();
        }
        inner.insert(field, item);
    }

    fn unset(&mut self, (table, key, field): &Leaf) {
        let Some(outer) = self
            .doc
            .as_table_mut()
            .get_mut(table)
            .and_then(|t| t.as_table_like_mut())
        else {
            return;
        };
        let Some(inner) = outer.get_mut(key).and_then(|i| i.as_table_like_mut()) else {
            return;
        };
        if inner.remove(field).is_some() {
            self.changed = true;
        }
        if inner.is_empty() {
            outer.remove(key);
        }
    }

    fn add_member(&mut self, table: &str, key: &str, member: &str) -> bool {
        if self.members(table, key).iter().any(|m| m == member) {
            return false;
        }
        let root = self.doc.as_table_mut();
        let outer = root
            .entry(table)
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
        let Some(outer) = outer.as_table_like_mut() else {
            return false;
        };
        let list = outer
            .entry(key)
            .or_insert_with(|| toml_edit::value(toml_edit::Array::new()));
        let Some(list) = list.as_array_mut() else {
            return false;
        };
        list.push(member);
        self.changed = true;
        true
    }

    fn remove_member(&mut self, table: &str, key: &str, member: &str) -> bool {
        let Some(list) = self
            .doc
            .as_table_mut()
            .get_mut(table)
            .and_then(|t| t.as_table_like_mut())
            .and_then(|t| t.get_mut(key))
            .and_then(|v| v.as_array_mut())
        else {
            return false;
        };
        let before = list.len();
        let lead = list.get(0).and_then(|v| v.decor().prefix().cloned());
        list.retain(|v| v.as_str() != Some(member));
        if let (Some(lead), Some(first)) = (lead, list.get_mut(0)) {
            first.decor_mut().set_prefix(lead);
        }
        let removed = list.len() != before;
        let emptied = list.is_empty();
        self.changed |= removed;
        if removed && emptied {
            let root = self.doc.as_table_mut();
            if let Some(outer) = root.get_mut(table).and_then(|t| t.as_table_like_mut()) {
                outer.remove(key);
                if outer.is_empty() {
                    root.remove(table);
                }
            }
        }
        removed
    }

    /// The document as text, its leading comments still leading: toml_edit
    /// keeps them on whichever item follows, which may have moved or gone.
    fn render(&self) -> String {
        let mut doc = self.doc.clone();
        if !self.header.is_empty() {
            let trailing = doc.trailing().as_str().unwrap_or_default().to_string();
            if let Some(rest) = trailing.strip_prefix(self.header.as_str()) {
                doc.set_trailing(rest);
            }
        }
        let text = doc.to_string();
        if self.header.is_empty() || text.starts_with(&self.header) {
            return text;
        }
        let body = text.trim_start_matches('\n');
        if body.is_empty() {
            self.header.clone()
        } else {
            format!("{}\n{body}", self.header)
        }
    }

    /// Move this document from what `base` sets to what `next` sets: a
    /// setting the operator left as `base` had it follows the template; one
    /// they changed is theirs. `next` of `None` takes the template out.
    /// A set member goes only when this template added it and no other
    /// template declares it.
    fn merge_fragment(&mut self, base: &Toml, next: Option<&Toml>, scope: Scope<'_>) -> Fragment {
        let base_leaves = base.leaves();
        let next_leaves = next.map(Toml::leaves).unwrap_or_default();
        let ours = self.leaves();
        let keys: BTreeSet<&Leaf> = base_leaves.keys().chain(next_leaves.keys()).collect();
        let mut out = Fragment {
            owned: scope.owned.clone(),
            ..Fragment::default()
        };
        for leaf in keys {
            if scope.keep.contains(&(leaf.0.clone(), leaf.1.clone())) {
                continue;
            }
            let before = base_leaves.get(leaf);
            let after = next_leaves.get(leaf);
            let current = ours.get(leaf);
            if before == after || current == after {
                continue;
            }
            if current != before {
                if after.is_some() && current.is_some() {
                    out.kept
                        .push(format!("[{}.\"{}\"] {}", leaf.0, leaf.1, leaf.2));
                }
                continue;
            }
            match (after, next.and_then(|n| n.item(leaf))) {
                (Some(_), Some(item)) => self.set(leaf, item),
                _ => self.unset(leaf),
            }
        }

        for (table, key) in SETS {
            let network = *table == "network_lexicons";
            let before: BTreeSet<String> = base.members(table, key).into_iter().collect();
            let after: BTreeSet<String> = next
                .map(|n| n.members(table, key))
                .unwrap_or_default()
                .into_iter()
                .collect();
            let owned = if network {
                &mut out.owned.network_lexicons
            } else {
                &mut out.owned.labels
            };
            for member in after.difference(&before) {
                if self.add_member(table, key, member) {
                    owned.insert(member.clone());
                    if network {
                        out.network_added.push(member.clone());
                    }
                }
            }
            let elsewhere = if network {
                &scope.others.network
            } else {
                &scope.others.labels
            };
            for member in before.difference(&after) {
                if !owned.remove(member) {
                    continue;
                }
                match elsewhere.get(member) {
                    Some(other) => self.hand_over(other, table, member),
                    None => {
                        if self.remove_member(table, key, member) && network {
                            out.network_removed.push(member.clone());
                        }
                    }
                }
            }
        }
        out
    }
}

/// What `merge_fragment` may touch.
struct Scope<'a> {
    others: &'a Others,
    /// The set members this template added earlier.
    owned: &'a Owned,
    /// `(table, key)` entries left as they are, such as the settings of a
    /// lexicon the operator keeps.
    keep: &'a BTreeSet<(String, String)>,
}

/// The set members a template added, as `[templates]` records them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Owned {
    network_lexicons: BTreeSet<String>,
    labels: BTreeSet<String>,
}

impl Owned {
    fn of(entry: &InstalledTemplate) -> Self {
        Self {
            network_lexicons: entry.network_lexicons.iter().cloned().collect(),
            labels: entry.labels.iter().cloned().collect(),
        }
    }

    fn record(&self, entry: &mut InstalledTemplate) {
        entry.network_lexicons = self.network_lexicons.iter().cloned().collect();
        entry.labels = self.labels.iter().cloned().collect();
    }
}

#[derive(Debug, Default)]
struct Fragment {
    network_added: Vec<String>,
    network_removed: Vec<String>,
    owned: Owned,
    /// Settings whose operator value stays over the template's.
    kept: Vec<String>,
}

/// The comment lines a file opens with, up to its first blank line or
/// anything else.
fn header(text: &str) -> String {
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        if !line.trim_start().starts_with('#') {
            break;
        }
        out.push_str(line);
    }
    out
}

/// A setting's value without its layout, so two spellings compare equal.
fn plain(item: &toml_edit::Item) -> Option<toml::Value> {
    let value = item.clone().into_value().ok()?;
    let text = format!("v = {}", value.decorated("", ""));
    let mut table: toml::Table = toml::from_str(&text).ok()?;
    table.remove("v")
}

#[cfg(test)]
mod tests;
