use super::*;
use crate::config::project::parse_project_config;
use crate::template::package::{pack, read_archive};

const LEX: &str = "src/lexicons/dev/happyview/bookmarks/listBookmarks.json";
const SCRIPT: &str = "src/lexicons/dev/happyview/bookmarks/listBookmarks.lua";
const MODULE: &str = "src/lib/templates/bookmarks/util.lua";

fn lexicon(description: &str, extra: &str) -> String {
    format!(
        r#"{{"lexicon":1,"id":"dev.happyview.bookmarks.listBookmarks","defs":{{"main":{{"type":"query","description":"{description}"{extra}}}}}}}"#
    )
}

fn package(version: &str, fragment: &str, files: &[(&str, &str)]) -> Package {
    let mut all = Files::from([(
        "template.toml".to_string(),
        format!(
            "[template]\nid = \"bookmarks\"\nname = \"Bookmarks\"\nversion = \"{version}\"\nlicense = \"MIT\"\nhappyview = \">=3.0.0-beta.1\"\n"
        )
        .into_bytes(),
    )]);
    all.insert(PROJECT_FILE.into(), fragment.as_bytes().to_vec());
    for (path, text) in files {
        all.insert(path.to_string(), text.as_bytes().to_vec());
    }
    read_archive(&pack(&all)).unwrap()
}

const FRAGMENT: &str = "[network_lexicons]\ninclude = [\"community.lexicon.bookmarks.bookmark\"]\n\n[lexicons.\"community.lexicon.bookmarks.bookmark\"]\nbackfill = false\n";

fn v1() -> Package {
    package(
        "1.0.0",
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 1\n"),
            (MODULE, "return {}\n"),
        ],
    )
}

fn project(toml: &str, files: &[(&str, &str)]) -> Files {
    let mut out = Files::from([(PROJECT_FILE.to_string(), toml.as_bytes().to_vec())]);
    for (path, text) in files {
        out.insert(path.to_string(), text.as_bytes().to_vec());
    }
    out
}

fn none() -> BTreeMap<String, Resolution> {
    BTreeMap::new()
}

fn opts(resolutions: &BTreeMap<String, Resolution>) -> Options<'_> {
    Options::new(resolutions, Markers::Refuse)
}

fn source() -> Source {
    Source {
        url: Some("https://example.com/bookmarks-1.0.0.tar.gz".into()),
        ..Source::default()
    }
}

fn text(files: &Files, path: &str) -> String {
    String::from_utf8(files[path].clone()).unwrap()
}

fn config(files: &Files) -> crate::config::project::ProjectConfig {
    parse_project_config(
        &text(files, PROJECT_FILE),
        std::path::Path::new(PROJECT_FILE),
    )
    .unwrap()
}

fn actions(plan: &Plan) -> Vec<(String, Action)> {
    plan.changes
        .iter()
        .map(|c| (c.path.clone(), c.action))
        .collect()
}

fn installed(base: &Package) -> Files {
    let r = none();
    add(
        &project("# mine\n", &[]),
        base,
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap()
    .files
}

#[test]
fn a_clean_add_writes_every_file_the_fragment_and_the_record() {
    let pkg = v1();
    let r = none();
    let plan = add(
        &project(
            "# My project\n[happyview]\nversion = \"3.0.0\" # pinned\n",
            &[],
        ),
        &pkg,
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap();
    assert!(plan.is_clean(), "{:?}", plan.conflicts);
    assert_eq!(
        actions(&plan),
        [
            (LEX.to_string(), Action::Added),
            (SCRIPT.to_string(), Action::Added),
            (MODULE.to_string(), Action::Added),
        ]
    );
    assert_eq!(plan.network_added, ["community.lexicon.bookmarks.bookmark"]);
    let toml = text(&plan.files, PROJECT_FILE);
    assert!(toml.starts_with("# My project\n"), "{toml}");
    assert!(toml.contains("version = \"3.0.0\" # pinned"), "{toml}");
    let c = config(&plan.files);
    assert!(c.declares_network_lexicon("community.lexicon.bookmarks.bookmark"));
    assert_eq!(
        c.lexicons["community.lexicon.bookmarks.bookmark"].backfill,
        Some(false)
    );
    let entry = &c.templates["bookmarks"];
    assert_eq!(entry.version, "1.0.0");
    assert_eq!(entry.sha256, pkg.sha256);
    assert_eq!(
        entry.url.as_deref(),
        Some("https://example.com/bookmarks-1.0.0.tar.gz")
    );
    assert!(entry.detached.is_empty());
}

#[test]
fn installing_twice_is_refused() {
    let pkg = v1();
    let r = none();
    let err = add(
        &installed(&pkg),
        &pkg,
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap_err();
    assert_eq!(err, MergeError::AlreadyInstalled("bookmarks".into()));
}

#[test]
fn an_identical_or_equivalent_file_is_adopted() {
    let pkg = v1();
    let r = none();
    let plan = add(
        &project(
            "",
            &[
                (SCRIPT, "return 1\n"),
                (LEX, &lexicon("Lists bookmarks", "")),
            ],
        ),
        &pkg,
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap();
    assert!(plan.is_clean(), "{:?}", plan.conflicts);
    assert!(actions(&plan).contains(&(SCRIPT.into(), Action::Adopted)));
    assert!(actions(&plan).contains(&(LEX.into(), Action::Adopted)));
    assert_eq!(
        text(&plan.files, LEX),
        lexicon("Lists bookmarks", ""),
        "the operator's wording stays"
    );
}

#[test]
fn a_differing_file_is_a_conflict_until_resolved() {
    let pkg = v1();
    let theirs = project("", &[(SCRIPT, "return 2\n")]);
    let r = none();
    let plan = add(&theirs, &pkg, &source(), &Others::default(), &opts(&r)).unwrap();
    assert_eq!(plan.conflicts.len(), 1);
    assert_eq!(plan.conflicts[0].path, SCRIPT);
    assert_eq!(plan.conflicts[0].reason, ConflictReason::Differs);
    assert_eq!(
        plan.conflicts[0].choices,
        [Resolution::Keep, Resolution::Replace]
    );

    let keep = BTreeMap::from([(SCRIPT.to_string(), Resolution::Keep)]);
    let plan = add(&theirs, &pkg, &source(), &Others::default(), &opts(&keep)).unwrap();
    assert!(plan.is_clean());
    assert_eq!(text(&plan.files, SCRIPT), "return 2\n");
    assert_eq!(
        config(&plan.files).templates["bookmarks"].detached,
        [SCRIPT]
    );

    let replace = BTreeMap::from([(SCRIPT.to_string(), Resolution::Replace)]);
    let plan = add(
        &theirs,
        &pkg,
        &source(),
        &Others::default(),
        &opts(&replace),
    )
    .unwrap();
    assert_eq!(text(&plan.files, SCRIPT), "return 1\n");
    assert!(
        config(&plan.files).templates["bookmarks"]
            .detached
            .is_empty()
    );

    let wrong = BTreeMap::from([(SCRIPT.to_string(), Resolution::Remove)]);
    let err = add(&theirs, &pkg, &source(), &Others::default(), &opts(&wrong)).unwrap_err();
    assert!(matches!(err, MergeError::BadResolution { .. }), "{err:?}");
}

#[test]
fn a_differing_lexicon_conflict_lists_its_changes() {
    let pkg = v1();
    let r = none();
    let plan = add(
        &project(
            "",
            &[(
                LEX,
                &lexicon("List", ",\"output\":{\"encoding\":\"text/plain\"}"),
            )],
        ),
        &pkg,
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap();
    assert_eq!(plan.conflicts.len(), 1);
    assert!(!plan.conflicts[0].changes.is_empty());
}

#[test]
fn a_file_another_template_tracks_differently_can_only_be_detached() {
    let pkg = v1();
    let mut others = Others::default();
    others
        .files
        .insert(SCRIPT.into(), ("other".into(), b"return 9\n".to_vec()));
    let r = none();
    let plan = add(
        &project("", &[(SCRIPT, "return 9\n")]),
        &pkg,
        &source(),
        &others,
        &opts(&r),
    )
    .unwrap();
    assert_eq!(plan.conflicts[0].reason, ConflictReason::OtherTemplate);
    assert_eq!(plan.conflicts[0].other_template.as_deref(), Some("other"));
    assert_eq!(plan.conflicts[0].choices, [Resolution::Keep]);

    others
        .files
        .insert(SCRIPT.into(), ("other".into(), b"return 1\n".to_vec()));
    let plan = add(
        &project("", &[(SCRIPT, "return 1\n")]),
        &pkg,
        &source(),
        &others,
        &opts(&r),
    )
    .unwrap();
    assert!(actions(&plan).contains(&(SCRIPT.into(), Action::Shared)));
}

#[test]
fn a_setting_the_operator_already_has_is_theirs() {
    let pkg = v1();
    let r = none();
    let plan = add(
        &project(
            "[lexicons.\"community.lexicon.bookmarks.bookmark\"]\nbackfill = true\n",
            &[],
        ),
        &pkg,
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap();
    assert_eq!(
        config(&plan.files).lexicons["community.lexicon.bookmarks.bookmark"].backfill,
        Some(true)
    );
}

#[test]
fn markers_are_written_for_the_cli_instead_of_a_conflict() {
    let pkg = v1();
    let r = none();
    let plan = add(
        &project("", &[(SCRIPT, "return 2\n")]),
        &pkg,
        &source(),
        &Others::default(),
        &Options::new(&r, Markers::Write),
    )
    .unwrap();
    assert!(plan.is_clean());
    assert!(actions(&plan).contains(&(SCRIPT.into(), Action::Marked)));
    let written = text(&plan.files, SCRIPT);
    assert!(written.contains("<<<<<<< project\nreturn 2\n"), "{written}");
    assert!(
        written.contains(">>>>>>> template bookmarks 1.0.0"),
        "{written}"
    );
}

fn upgrade_with(
    current: &Files,
    base: &Package,
    next: &Package,
    resolutions: &BTreeMap<String, Resolution>,
) -> Plan {
    upgrade(
        current,
        base,
        next,
        &Source::default(),
        &Others::default(),
        &opts(resolutions),
    )
    .unwrap()
}

/// Each row of the design's table, in order: base vs current, base vs new.
#[test]
fn an_upgrade_follows_the_three_way_table() {
    let base = v1();
    let r = none();

    // same, same: nothing.
    let plan = upgrade_with(
        &installed(&base),
        &base,
        &package(
            "1.0.1",
            FRAGMENT,
            &[
                (LEX, &lexicon("List", "")),
                (SCRIPT, "return 1\n"),
                (MODULE, "return {}\n"),
            ],
        ),
        &r,
    );
    assert!(plan.changes.is_empty(), "{:?}", plan.changes);
    assert_eq!(config(&plan.files).templates["bookmarks"].version, "1.0.1");

    // same, changed: take the new version.
    let next = package(
        "1.1.0",
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 2\n"),
            (MODULE, "return {}\n"),
        ],
    );
    let plan = upgrade_with(&installed(&base), &base, &next, &r);
    assert_eq!(actions(&plan), [(SCRIPT.to_string(), Action::Updated)]);
    assert_eq!(text(&plan.files, SCRIPT), "return 2\n");

    // same, removed: remove.
    let next = package(
        "1.1.0",
        FRAGMENT,
        &[(LEX, &lexicon("List", "")), (SCRIPT, "return 1\n")],
    );
    let plan = upgrade_with(&installed(&base), &base, &next, &r);
    assert_eq!(actions(&plan), [(MODULE.to_string(), Action::Removed)]);
    assert!(!plan.files.contains_key(MODULE));

    // changed, same: keep the operator's.
    let mut edited = installed(&base);
    edited.insert(SCRIPT.into(), b"return 'mine'\n".to_vec());
    let next = package(
        "1.1.0",
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 1\n"),
            (MODULE, "return {}\n"),
        ],
    );
    let plan = upgrade_with(&edited, &base, &next, &r);
    assert!(plan.changes.is_empty());
    assert_eq!(text(&plan.files, SCRIPT), "return 'mine'\n");

    // changed, changed: conflict.
    let next = package(
        "1.1.0",
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 2\n"),
            (MODULE, "return {}\n"),
        ],
    );
    let plan = upgrade_with(&edited, &base, &next, &r);
    assert_eq!(plan.conflicts.len(), 1);
    assert_eq!(plan.conflicts[0].reason, ConflictReason::ChangedOnBoth);
    let keep = BTreeMap::from([(SCRIPT.to_string(), Resolution::Keep)]);
    let plan = upgrade_with(&edited, &base, &next, &keep);
    assert_eq!(
        config(&plan.files).templates["bookmarks"].detached,
        [SCRIPT]
    );
    assert_eq!(text(&plan.files, SCRIPT), "return 'mine'\n");

    // changed, removed: conflict, keep as detached or remove.
    let next = package(
        "1.1.0",
        FRAGMENT,
        &[(LEX, &lexicon("List", "")), (MODULE, "return {}\n")],
    );
    let plan = upgrade_with(&edited, &base, &next, &r);
    assert_eq!(plan.conflicts[0].reason, ConflictReason::ChangedButRemoved);
    assert_eq!(
        plan.conflicts[0].choices,
        [Resolution::Keep, Resolution::Remove]
    );
    let remove = BTreeMap::from([(SCRIPT.to_string(), Resolution::Remove)]);
    let plan = upgrade_with(&edited, &base, &next, &remove);
    assert!(!plan.files.contains_key(SCRIPT));

    // absent, added: add, or a conflict when the path holds something else.
    const NEW: &str = "src/jobs/sweep.lua";
    let next = package(
        "1.1.0",
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 1\n"),
            (MODULE, "return {}\n"),
            (NEW, "sweep()\n"),
        ],
    );
    let plan = upgrade_with(&installed(&base), &base, &next, &r);
    assert_eq!(actions(&plan), [(NEW.to_string(), Action::Added)]);
    let mut occupied = installed(&base);
    occupied.insert(NEW.into(), b"other()\n".to_vec());
    let plan = upgrade_with(&occupied, &base, &next, &r);
    assert_eq!(plan.conflicts[0].path, NEW);
    assert_eq!(plan.conflicts[0].reason, ConflictReason::Differs);
}

#[test]
fn a_detached_file_is_skipped_by_upgrades() {
    let base = v1();
    let theirs = project("", &[(SCRIPT, "return 'mine'\n")]);
    let keep = BTreeMap::from([(SCRIPT.to_string(), Resolution::Keep)]);
    let current = add(&theirs, &base, &source(), &Others::default(), &opts(&keep))
        .unwrap()
        .files;
    let next = package(
        "1.1.0",
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 2\n"),
            (MODULE, "return {}\n"),
        ],
    );
    let plan = upgrade_with(&current, &base, &next, &none());
    assert!(plan.is_clean());
    assert_eq!(text(&plan.files, SCRIPT), "return 'mine'\n");
    assert_eq!(
        config(&plan.files).templates["bookmarks"].detached,
        [SCRIPT]
    );
    assert_eq!(config(&plan.files).templates["bookmarks"].url, source().url);
}

#[test]
fn an_upgrade_merges_settings_key_by_key_and_includes_as_a_set() {
    let base = v1();
    let mut current = installed(&base);
    let toml = text(&current, PROJECT_FILE)
        .replace("backfill = false", "backfill = false\nindexed = false");
    current.insert(PROJECT_FILE.into(), toml.into_bytes());
    let fragment = "[network_lexicons]\ninclude = [\"community.lexicon.bookmarks.bookmark\", \"community.lexicon.bookmarks.defs\"]\n\n[lexicons.\"community.lexicon.bookmarks.bookmark\"]\nbackfill = true\nindexed = true\n";
    let next = package(
        "2.0.0",
        fragment,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 1\n"),
            (MODULE, "return {}\n"),
        ],
    );
    let plan = upgrade_with(&current, &base, &next, &none());
    let c = config(&plan.files);
    let lex = &c.lexicons["community.lexicon.bookmarks.bookmark"];
    assert_eq!(lex.backfill, Some(true), "untouched: follows the template");
    assert_eq!(lex.indexed, Some(false), "the operator's");
    assert_eq!(plan.network_added, ["community.lexicon.bookmarks.defs"]);
}

#[test]
fn a_breaking_lexicon_change_is_reported() {
    let base = v1();
    let next = package(
        "2.0.0",
        FRAGMENT,
        &[
            (
                LEX,
                r#"{"lexicon":1,"id":"dev.happyview.bookmarks.listBookmarks","defs":{"main":{"type":"procedure"}}}"#,
            ),
            (SCRIPT, "return 1\n"),
            (MODULE, "return {}\n"),
        ],
    );
    let plan = upgrade_with(&installed(&base), &base, &next, &none());
    assert_eq!(plan.breaking.len(), 1);
    assert_eq!(
        plan.breaking[0].nsid,
        "dev.happyview.bookmarks.listBookmarks"
    );
}

#[test]
fn an_upgrade_needs_the_installed_base() {
    let base = v1();
    let other = package("1.0.1", FRAGMENT, &[(SCRIPT, "return 1\n")]);
    let err = upgrade(
        &installed(&base),
        &other,
        &other,
        &Source::default(),
        &Others::default(),
        &opts(&none()),
    )
    .unwrap_err();
    assert!(matches!(err, MergeError::WrongBase { .. }), "{err:?}");
}

#[test]
fn a_cli_upgrade_merges_text_on_both_sides() {
    let base = package("1.0.0", FRAGMENT, &[(SCRIPT, "a\nb\nc\n")]);
    let mut current = installed(&base);
    current.insert(SCRIPT.into(), b"A\nb\nc\n".to_vec());
    let next = package("1.1.0", FRAGMENT, &[(SCRIPT, "a\nb\nC\n")]);
    let r = none();
    let plan = upgrade(
        &current,
        &base,
        &next,
        &Source::default(),
        &Others::default(),
        &Options::new(&r, Markers::Write),
    )
    .unwrap();
    assert!(plan.is_clean());
    assert_eq!(text(&plan.files, SCRIPT), "A\nb\nC\n");
    assert_eq!(actions(&plan), [(SCRIPT.to_string(), Action::Updated)]);
}

#[test]
fn removal_takes_untouched_files_and_asks_about_the_rest() {
    let base = v1();
    let mut current = installed(&base);
    current.insert(SCRIPT.into(), b"return 'mine'\n".to_vec());
    let plan = remove(&current, &base, &Others::default(), false, &opts(&none())).unwrap();
    let reasons: Vec<_> = plan
        .conflicts
        .iter()
        .map(|c| (c.path.as_str(), c.reason))
        .collect();
    assert_eq!(
        reasons,
        [
            (LEX, ConflictReason::LexiconOnRemove),
            (SCRIPT, ConflictReason::ChangedOnRemove),
        ]
    );
    assert!(actions(&plan).contains(&(MODULE.into(), Action::Removed)));

    let choices = BTreeMap::from([
        (LEX.to_string(), Resolution::Remove),
        (SCRIPT.to_string(), Resolution::Keep),
    ]);
    let plan = remove(&current, &base, &Others::default(), false, &opts(&choices)).unwrap();
    assert!(plan.is_clean());
    assert!(!plan.files.contains_key(LEX));
    assert!(!plan.files.contains_key(MODULE));
    assert_eq!(text(&plan.files, SCRIPT), "return 'mine'\n");
    assert_eq!(
        plan.network_removed,
        ["community.lexicon.bookmarks.bookmark"]
    );
    let toml = text(&plan.files, PROJECT_FILE);
    assert!(toml.starts_with("# mine\n"), "{toml}");
    let c = config(&plan.files);
    assert!(c.templates.is_empty());
    assert!(c.network_lexicons.include.is_empty());
    assert!(c.lexicons.is_empty(), "{toml}");
}

#[test]
fn removal_leaves_shared_and_detached_files() {
    let base = v1();
    let theirs = project("", &[(SCRIPT, "return 'mine'\n")]);
    let keep = BTreeMap::from([(SCRIPT.to_string(), Resolution::Keep)]);
    let current = add(&theirs, &base, &source(), &Others::default(), &opts(&keep))
        .unwrap()
        .files;
    let mut others = Others::default();
    others
        .files
        .insert(MODULE.into(), ("other".into(), b"return {}\n".to_vec()));
    others.network.insert(
        "community.lexicon.bookmarks.bookmark".into(),
        "other".into(),
    );
    let choices = BTreeMap::from([(LEX.to_string(), Resolution::Remove)]);
    let plan = remove(&current, &base, &others, false, &opts(&choices)).unwrap();
    assert!(plan.is_clean(), "{:?}", plan.conflicts);
    assert_eq!(
        text(&plan.files, SCRIPT),
        "return 'mine'\n",
        "detached stays"
    );
    assert!(plan.files.contains_key(MODULE), "shared stays");
    assert!(actions(&plan).contains(&(MODULE.into(), Action::Shared)));
    assert!(plan.network_removed.is_empty());
    assert!(config(&plan.files).declares_network_lexicon("community.lexicon.bookmarks.bookmark"));
}

#[test]
fn removal_with_keep_files_leaves_everything_but_the_record() {
    let base = v1();
    let plan = remove(
        &installed(&base),
        &base,
        &Others::default(),
        true,
        &opts(&none()),
    )
    .unwrap();
    assert!(plan.is_clean());
    assert!(plan.files.contains_key(LEX) && plan.files.contains_key(SCRIPT));
    let c = config(&plan.files);
    assert!(c.templates.is_empty());
    assert!(c.declares_network_lexicon("community.lexicon.bookmarks.bookmark"));
}

#[test]
fn a_backfill_choice_and_a_plugin_entry_are_written_to_happyview_toml() {
    let mut files = installed(&v1());
    set_backfill(&mut files, "community.lexicon.bookmarks.bookmark", true).unwrap();
    assert!(
        name_plugin(
            &mut files,
            "interpreters",
            "lua",
            "did:plc:mo7vq4jbioxwafy5zkcc3eux",
            "happyview-lua",
            "0.2.0"
        )
        .unwrap()
    );
    assert!(
        !name_plugin(
            &mut files,
            "interpreters",
            "lua2",
            "did:plc:mo7vq4jbioxwafy5zkcc3eux",
            "happyview-lua",
            "0.3.0"
        )
        .unwrap()
    );
    let c = config(&files);
    assert_eq!(
        c.lexicons["community.lexicon.bookmarks.bookmark"].backfill,
        Some(true)
    );
    assert_eq!(c.interpreters["lua"].name, "happyview-lua");
    assert_eq!(c.interpreters["lua"].version.as_deref(), Some("0.2.0"));
    assert!(text(&files, PROJECT_FILE).starts_with("# mine\n"));
}

const LABELER: &str = "did:plc:labelerlabelerlabeler00";
const NETWORK: &str = "community.lexicon.bookmarks.bookmark";

fn labelled() -> Package {
    package(
        "1.0.0",
        &format!("{FRAGMENT}\n[labels]\nsubscribe = [\"{LABELER}\"]\n"),
        &[(LEX, &lexicon("List", "")), (SCRIPT, "return 1\n")],
    )
}

#[test]
fn removal_drops_only_the_entries_the_template_added() {
    let base = labelled();
    let added = installed(&base);
    let entry = &config(&added).templates["bookmarks"];
    assert_eq!(entry.network_lexicons, [NETWORK]);
    assert_eq!(entry.labels, [LABELER]);
    let choices = BTreeMap::from([(LEX.to_string(), Resolution::Remove)]);
    let plan = remove(&added, &base, &Others::default(), false, &opts(&choices)).unwrap();
    let c = config(&plan.files);
    assert!(c.network_lexicons.include.is_empty());
    assert!(c.labels.subscribe.is_empty());

    let own = project(
        &format!(
            "[network_lexicons]\ninclude = [\"{NETWORK}\"]\n\n[labels]\nsubscribe = [\"{LABELER}\"]\n"
        ),
        &[],
    );
    let r = none();
    let added = add(&own, &base, &source(), &Others::default(), &opts(&r))
        .unwrap()
        .files;
    let entry = &config(&added).templates["bookmarks"];
    assert!(entry.network_lexicons.is_empty() && entry.labels.is_empty());
    let plan = remove(&added, &base, &Others::default(), false, &opts(&choices)).unwrap();
    assert!(plan.network_removed.is_empty());
    let c = config(&plan.files);
    assert!(c.declares_network_lexicon(NETWORK));
    assert_eq!(c.labels.subscribe, [LABELER]);
}

#[test]
fn removal_keeps_a_labeler_another_template_subscribes_to() {
    let base = labelled();
    let added = installed(&base);
    let mut others = Others::default();
    others.labels.insert(LABELER.into(), "other".into());
    let choices = BTreeMap::from([(LEX.to_string(), Resolution::Remove)]);
    let plan = remove(&added, &base, &others, false, &opts(&choices)).unwrap();
    assert_eq!(config(&plan.files).labels.subscribe, [LABELER]);
}

#[test]
fn a_kept_lexicon_keeps_its_settings() {
    let base = package(
        "1.0.0",
        "[lexicons.\"dev.happyview.bookmarks.listBookmarks\"]\ntoken_cost = 3\n",
        &[(LEX, &lexicon("List", ""))],
    );
    let added = installed(&base);
    let keep = BTreeMap::from([(LEX.to_string(), Resolution::Keep)]);
    let plan = remove(&added, &base, &Others::default(), false, &opts(&keep)).unwrap();
    assert!(plan.files.contains_key(LEX));
    assert_eq!(
        config(&plan.files).lexicons["dev.happyview.bookmarks.listBookmarks"].token_cost,
        Some(3)
    );

    let gone = BTreeMap::from([(LEX.to_string(), Resolution::Remove)]);
    let plan = remove(&added, &base, &Others::default(), false, &opts(&gone)).unwrap();
    assert!(config(&plan.files).lexicons.is_empty());
}

#[test]
fn removal_keeps_files_while_another_template_is_unreadable() {
    let base = v1();
    let added = installed(&base);
    let mut others = Others::default();
    others.add_unreadable("other", &InstalledTemplate::default());
    let plan = remove(&added, &base, &others, false, &opts(&none())).unwrap();
    assert!(plan.is_clean(), "{:?}", plan.conflicts);
    assert!(plan.files.contains_key(MODULE) && plan.files.contains_key(SCRIPT));
}

#[test]
fn an_operator_value_kept_over_the_template_is_listed() {
    let r = none();
    let plan = add(
        &project(&format!("[lexicons.\"{NETWORK}\"]\nbackfill = true\n"), &[]),
        &v1(),
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap();
    assert_eq!(
        plan.settings_kept,
        [format!("[lexicons.\"{NETWORK}\"] backfill")]
    );
}

#[test]
fn an_upgrade_adding_a_file_another_template_tracks_shares_or_detaches_it() {
    const OTHER: &str = "src/lexicons/dev/happyview/bookmarks/shared.lua";
    let base = v1();
    let next = package(
        "1.1.0",
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 1\n"),
            (MODULE, "return {}\n"),
            (OTHER, "return 'shared'\n"),
        ],
    );
    let mut current = installed(&base);
    current.insert(OTHER.into(), b"return 'shared'\n".to_vec());
    let mut others = Others::default();
    others.files.insert(
        OTHER.into(),
        ("other".into(), b"return 'shared'\n".to_vec()),
    );
    let r = none();
    let plan = upgrade(
        &current,
        &base,
        &next,
        &Source::default(),
        &others,
        &opts(&r),
    )
    .unwrap();
    assert!(actions(&plan).contains(&(OTHER.into(), Action::Shared)));

    current.insert(OTHER.into(), b"return 'theirs'\n".to_vec());
    let plan = upgrade(
        &current,
        &base,
        &next,
        &Source::default(),
        &others,
        &opts(&r),
    )
    .unwrap();
    assert_eq!(plan.conflicts[0].reason, ConflictReason::OtherTemplate);
    assert_eq!(plan.conflicts[0].choices, [Resolution::Keep]);
}

#[test]
fn a_kept_entry_passes_to_the_template_still_declaring_it() {
    let base = labelled();
    let mut added = installed(&base);
    let mut toml = text(&added, PROJECT_FILE);
    toml.push_str(&format!(
        "\n[templates.other]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n",
        "a".repeat(64)
    ));
    added.insert(PROJECT_FILE.into(), toml.into_bytes());
    let mut others = Others::default();
    others.labels.insert(LABELER.into(), "other".into());
    others.network.insert(NETWORK.into(), "other".into());
    let choices = BTreeMap::from([(LEX.to_string(), Resolution::Remove)]);
    let plan = remove(&added, &base, &others, false, &opts(&choices)).unwrap();
    let c = config(&plan.files);
    assert_eq!(c.labels.subscribe, [LABELER]);
    assert!(c.declares_network_lexicon(NETWORK));
    assert_eq!(c.templates["other"].labels, [LABELER]);
    assert_eq!(c.templates["other"].network_lexicons, [NETWORK]);
}

#[test]
fn a_project_file_is_only_kept_while_another_template_is_unreadable() {
    let mut others = Others::default();
    others.add_unreadable("other", &InstalledTemplate::default());
    let r = none();
    let plan = add(
        &project("", &[(SCRIPT, "return 9\n")]),
        &v1(),
        &source(),
        &others,
        &opts(&r),
    )
    .unwrap();
    assert_eq!(plan.conflicts[0].reason, ConflictReason::Differs);
    assert_eq!(plan.conflicts[0].choices, [Resolution::Keep]);
}

const OWN_PATHS: &str = "{\n  \"compilerOptions\": {\n    \"paths\": {\n      \"~/*\": [\"src/lib/*\"]\n    }\n  }\n}\n";

const ALIASED: &str = "src/lib/templates/bookmarks/feed.ts";

fn aliased(version: &str) -> Package {
    package(
        version,
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (SCRIPT, "return 1\n"),
            (MODULE, "return {}\n"),
            (
                ALIASED,
                "import { x } from \"@/lib/templates/bookmarks/x\";\n",
            ),
        ],
    )
}

#[test]
fn an_add_gives_a_config_with_its_own_paths_the_default_alias() {
    let r = none();
    let plan = add(
        &project("", &[("tsconfig.json", OWN_PATHS)]),
        &aliased("1.0.0"),
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap();
    assert!(
        actions(&plan).contains(&("tsconfig.json".to_string(), Action::Updated)),
        "{:?}",
        plan.changes
    );
    let config = text(&plan.files, "tsconfig.json");
    assert!(
        config.contains("\"@/*\": [\"src/*\"],\n      \"~/*\""),
        "{config}"
    );
}

#[test]
fn an_add_of_a_package_that_never_imports_the_alias_leaves_the_config_alone() {
    let r = none();
    let plan = add(
        &project("", &[("tsconfig.json", OWN_PATHS)]),
        &v1(),
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap();
    assert_eq!(text(&plan.files, "tsconfig.json"), OWN_PATHS);
}

#[test]
fn an_add_leaves_a_config_without_paths_alone() {
    let r = none();
    let config = "{ \"compilerOptions\": { \"strict\": true } }\n";
    let plan = add(
        &project("", &[("tsconfig.json", config)]),
        &aliased("1.0.0"),
        &source(),
        &Others::default(),
        &opts(&r),
    )
    .unwrap();
    assert_eq!(text(&plan.files, "tsconfig.json"), config);
    assert!(!actions(&plan).iter().any(|(p, _)| p == "tsconfig.json"));
}

#[test]
fn an_upgrade_gives_a_config_with_its_own_paths_the_default_alias() {
    let mut current = installed(&v1());
    current.insert("jsconfig.json".into(), OWN_PATHS.as_bytes().to_vec());
    let next = aliased("1.1.0");
    let plan = upgrade_with(&current, &v1(), &next, &none());
    assert!(plan.is_clean(), "{:?}", plan.conflicts);
    assert!(text(&plan.files, "jsconfig.json").contains("\"@/*\": [\"src/*\"]"));
}

const OPTED_OUT: &str = "{ \"compilerOptions\": { \"paths\": {} } }\n";
const HANDLER: &str = "src/lexicons/dev/happyview/bookmarks/listBookmarks.ts";
const HELPER: &str = "src/lib/templates/bookmarks/x.ts";

fn importing(version: &str, body: &str) -> Package {
    package(
        version,
        FRAGMENT,
        &[
            (LEX, &lexicon("List", "")),
            (
                HANDLER,
                &format!(
                    "import {{ x }} from \"@/lib/templates/bookmarks/x\";\nexport default () => x{body};\n"
                ),
            ),
            (HELPER, "export const x = 1;\n"),
        ],
    )
}

fn add_into(files: &Files, package: &Package) -> Plan {
    add(
        files,
        package,
        &source(),
        &Others::default(),
        &opts(&none()),
    )
    .unwrap()
}

/// The path a relative import in `from` names.
fn joined(from: &str, specifier: &str) -> String {
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for part in specifier.split('/') {
        match part {
            "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

#[test]
fn an_opted_out_project_gets_relative_imports_and_its_config_stays() {
    let plan = add_into(
        &project("", &[("tsconfig.json", OPTED_OUT)]),
        &importing("1.0.0", ""),
    );
    assert!(plan.is_clean(), "{:?}", plan.conflicts);
    let handler = text(&plan.files, HANDLER);
    assert_eq!(
        handler,
        "import { x } from \"../../../../lib/templates/bookmarks/x\";\nexport default () => x;\n"
    );
    assert_eq!(
        format!(
            "{}.ts",
            joined(HANDLER, "../../../../lib/templates/bookmarks/x")
        ),
        HELPER
    );
    assert!(plan.files.contains_key(HELPER));
    assert_eq!(text(&plan.files, "tsconfig.json"), OPTED_OUT);
    assert_eq!(
        plan.rewritten,
        [crate::template::imports::RewrittenImports {
            path: HANDLER.into(),
            imports: 1
        }]
    );
}

#[test]
fn a_project_mapping_the_alias_elsewhere_gets_relative_imports() {
    let config = r#"{ "compilerOptions": { "paths": { "@/*": ["src/vendor/*"] } } }"#;
    let plan = add_into(
        &project("", &[("tsconfig.json", config)]),
        &importing("1.0.0", ""),
    );
    assert!(text(&plan.files, HANDLER).contains("\"../../../../lib/templates/bookmarks/x\""));
    assert_eq!(text(&plan.files, "tsconfig.json"), config);
}

#[test]
fn a_project_with_the_default_or_an_addable_alias_keeps_the_imports() {
    for files in [
        project("", &[]),
        project("", &[("tsconfig.json", "{}")]),
        project("", &[("tsconfig.json", OWN_PATHS)]),
    ] {
        let plan = add_into(&files, &importing("1.0.0", ""));
        assert!(text(&plan.files, HANDLER).contains("\"@/lib/templates/bookmarks/x\""));
        assert!(plan.rewritten.is_empty());
    }
}

#[test]
fn an_upgrade_after_a_rewrite_merges_cleanly() {
    let base = importing("1.0.0", "");
    let installed = add_into(&project("", &[("tsconfig.json", OPTED_OUT)]), &base).files;
    let next = importing("1.1.0", " + 1");
    let plan = upgrade_with(&installed, &base, &next, &none());
    assert!(plan.is_clean(), "{:?}", plan.conflicts);
    assert_eq!(actions(&plan), [(HANDLER.to_string(), Action::Updated)]);
    assert_eq!(
        text(&plan.files, HANDLER),
        "import { x } from \"../../../../lib/templates/bookmarks/x\";\nexport default () => x + 1;\n"
    );
    assert_eq!(plan.rewritten.len(), 1);
}

#[test]
fn an_operator_edit_after_a_rewrite_still_conflicts() {
    let base = importing("1.0.0", "");
    let mut installed = add_into(&project("", &[("tsconfig.json", OPTED_OUT)]), &base).files;
    installed.insert(HANDLER.into(), b"export default () => 2;\n".to_vec());
    let plan = upgrade_with(&installed, &base, &importing("1.1.0", " + 1"), &none());
    assert_eq!(plan.conflicts.len(), 1, "{:?}", plan.conflicts);
    assert_eq!(plan.conflicts[0].path, HANDLER);
}

#[test]
fn a_removal_after_a_rewrite_takes_the_files() {
    let base = importing("1.0.0", "");
    let installed = add_into(&project("", &[("tsconfig.json", OPTED_OUT)]), &base).files;
    let choices = BTreeMap::from([(LEX.to_string(), Resolution::Remove)]);
    let plan = remove(
        &installed,
        &base,
        &Others::default(),
        false,
        &opts(&choices),
    )
    .unwrap();
    assert!(plan.is_clean(), "{:?}", plan.conflicts);
    assert!(!plan.files.contains_key(HANDLER));
    assert!(!plan.files.contains_key(HELPER));
}
