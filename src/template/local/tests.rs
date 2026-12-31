use super::*;

const SCRIPT: &str = "src/lexicons/dev/happyview/bookmarks/listBookmarks.lua";
const LEX: &str = "src/lexicons/dev/happyview/bookmarks/listBookmarks.json";
const LEX_DOC: &str = r#"{"lexicon":1,"id":"dev.happyview.bookmarks.listBookmarks","defs":{"main":{"type":"query"}}}"#;

fn write_tree(dir: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let target = dir.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, text).unwrap();
    }
}

fn package_dir(version: &str, script: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write_tree(
        dir.path(),
        &[
            (
                "template.toml",
                &format!(
                    "[template]\nid = \"bookmarks\"\nname = \"Bookmarks\"\nversion = \"{version}\"\nlicense = \"MIT\"\nhappyview = \">=3.0.0-beta.1\"\n\n[requires.interpreters]\nhappyview-lua = {{ did = \"did:plc:mo7vq4jbioxwafy5zkcc3eux\", version = \">=0.1.0\" }}\n\n[variables.BOOKMARKS_SCOPE]\ndescription = \"Who to index.\"\ndefault = \"all\"\nrequired = true\n"
                ),
            ),
            (
                "happyview.toml",
                "[network_lexicons]\ninclude = [\"community.lexicon.bookmarks.bookmark\"]\n",
            ),
            (LEX, LEX_DOC),
            (SCRIPT, script),
            ("tests/list.test.lua", "-- never installed\n"),
        ],
    );
    dir
}

fn fixture_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write_tree(
        dir.path(),
        &[
            (
                "happyview.toml",
                "# The fixture\n[happyview]\nversion = \"3.0.0\"\n",
            ),
            ("src/jobs/tidy.lua", "return 1\n"),
        ],
    );
    dir
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

async fn add_dir(
    root: &Path,
    pkg: &Path,
    resolutions: &BTreeMap<String, Resolution>,
) -> (u8, String) {
    let mut out = Vec::new();
    let code = add(
        root,
        &Origin::Path(pkg.to_path_buf()),
        None,
        resolutions,
        &mut out,
    )
    .await;
    (code, String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn add_writes_the_files_keeps_the_package_and_says_what_it_needs() {
    let project = fixture_project();
    let pkg = package_dir("1.0.0", "return {}\n");
    let (code, out) = add_dir(project.path(), pkg.path(), &BTreeMap::new()).await;
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("added bookmarks 1.0.0:"), "{out}");
    assert!(out.contains(&format!("added: {SCRIPT}")), "{out}");
    assert!(
        out.contains("needs the interpreter happyview-lua >=0.1.0"),
        "{out}"
    );
    assert!(
        out.contains("set BOOKMARKS_SCOPE in .env (required, default 'all')"),
        "{out}"
    );
    assert_eq!(read(project.path(), SCRIPT), "return {}\n");
    assert!(!project.path().join("src/tests").exists());
    let toml = read(project.path(), "happyview.toml");
    assert!(toml.starts_with("# The fixture\n"), "{toml}");
    let config = config(project.path()).unwrap();
    let entry = &config.templates["bookmarks"];
    assert!(cache_path(project.path(), &entry.sha256).exists());

    let mut listed = Vec::new();
    assert_eq!(list(project.path(), &mut listed), 0);
    assert_eq!(
        String::from_utf8(listed).unwrap(),
        "bookmarks 1.0.0 from a local package\n"
    );
}

#[tokio::test]
async fn add_gives_the_projects_own_paths_the_default_alias() {
    let project = fixture_project();
    write_tree(
        project.path(),
        &[(
            "tsconfig.json",
            "{ \"compilerOptions\": { \"paths\": { \"~/*\": [\"src/lib/*\"] } } }\n",
        )],
    );
    let pkg = package_dir("1.0.0", "return {}\n");
    write_tree(
        pkg.path(),
        &[(
            "src/lib/templates/bookmarks/feed.ts",
            "import { x } from '@/lib/templates/bookmarks/x';\n",
        )],
    );
    let (code, out) = add_dir(project.path(), pkg.path(), &BTreeMap::new()).await;
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("updated: tsconfig.json"), "{out}");
    assert_eq!(
        read(project.path(), "tsconfig.json"),
        "{ \"compilerOptions\": { \"paths\": { \"@/*\": [\"src/*\"], \"~/*\": [\"src/lib/*\"] } } }\n"
    );
}

#[tokio::test]
async fn add_makes_the_imports_relative_for_a_project_that_opted_out() {
    let project = fixture_project();
    let config = "{ \"compilerOptions\": { \"paths\": {} } }\n";
    write_tree(project.path(), &[("tsconfig.json", config)]);
    let pkg = package_dir("1.0.0", "return {}\n");
    write_tree(
        pkg.path(),
        &[
            (
                "src/lib/templates/bookmarks/feed.ts",
                "import { x } from '@/lib/templates/bookmarks/x';\n",
            ),
            ("src/lib/templates/bookmarks/x.ts", "export const x = 1;\n"),
        ],
    );
    let (code, out) = add_dir(project.path(), pkg.path(), &BTreeMap::new()).await;
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("rewrote 1 import in src/lib/templates/bookmarks/feed.ts to relative paths"),
        "{out}"
    );
    assert_eq!(
        read(project.path(), "src/lib/templates/bookmarks/feed.ts"),
        "import { x } from './x';\n"
    );
    assert_eq!(read(project.path(), "tsconfig.json"), config);
}

#[tokio::test]
async fn a_conflicting_file_gets_markers_or_the_choice_given() {
    let project = fixture_project();
    write_tree(project.path(), &[(SCRIPT, "return 'mine'\n")]);
    let pkg = package_dir("1.0.0", "return {}\n");
    let (code, out) = add_dir(project.path(), pkg.path(), &BTreeMap::new()).await;
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(&format!("conflict, marked for you to resolve: {SCRIPT}")),
        "{out}"
    );
    let marked = read(project.path(), SCRIPT);
    assert!(
        marked.contains("<<<<<<< project\nreturn 'mine'\n"),
        "{marked}"
    );

    let project = fixture_project();
    write_tree(project.path(), &[(SCRIPT, "return 'mine'\n")]);
    let keep = BTreeMap::from([(SCRIPT.to_string(), Resolution::Keep)]);
    let (code, out) = add_dir(project.path(), pkg.path(), &keep).await;
    assert_eq!(code, 0, "{out}");
    assert_eq!(read(project.path(), SCRIPT), "return 'mine'\n");
    assert_eq!(
        config(project.path()).unwrap().templates["bookmarks"].detached,
        [SCRIPT]
    );
}

#[tokio::test]
async fn upgrade_and_remove_run_from_the_kept_base() {
    let project = fixture_project();
    let v1 = package_dir("1.0.0", "return {}\n");
    add_dir(project.path(), v1.path(), &BTreeMap::new()).await;
    let v1_sha = config(project.path()).unwrap().templates["bookmarks"]
        .sha256
        .clone();

    let v2 = package_dir("1.1.0", "return { v = 2 }\n");
    let mut out = Vec::new();
    let code = upgrade(
        project.path(),
        &Origin::Path(v2.path().to_path_buf()),
        None,
        &BTreeMap::new(),
        &mut out,
    )
    .await;
    let out = String::from_utf8(out).unwrap();
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("upgraded bookmarks 1.0.0 to 1.1.0:"), "{out}");
    assert_eq!(read(project.path(), SCRIPT), "return { v = 2 }\n");
    let entry = config(project.path()).unwrap().templates["bookmarks"].clone();
    assert_eq!(entry.version, "1.1.0");
    assert!(cache_path(project.path(), &entry.sha256).exists());
    assert_ne!(entry.sha256, v1_sha);

    let mut out = Vec::new();
    let code = remove(
        project.path(),
        "bookmarks",
        false,
        &BTreeMap::new(),
        &mut out,
    )
    .await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, 1, "the lexicon needs a choice: {text}");
    assert!(text.contains(&format!("{LEX}: a lexicon")), "{text}");
    assert!(project.path().join(SCRIPT).exists(), "nothing changed");

    let remove_lex = BTreeMap::from([(LEX.to_string(), Resolution::Remove)]);
    let mut out = Vec::new();
    let code = remove(project.path(), "bookmarks", false, &remove_lex, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, 0, "{text}");
    assert!(!project.path().join(SCRIPT).exists());
    assert!(!project.path().join(LEX).exists());
    assert!(project.path().join("src/jobs/tidy.lua").exists());
    let config = config(project.path()).unwrap();
    assert!(config.templates.is_empty());
    assert!(config.network_lexicons.include.is_empty());
    assert!(!cache_path(project.path(), &entry.sha256).exists());
    assert_eq!(
        read(project.path(), "happyview.toml"),
        "# The fixture\n[happyview]\nversion = \"3.0.0\"\n"
    );
}

#[tokio::test]
async fn a_missing_base_is_explained() {
    let project = fixture_project();
    let v1 = package_dir("1.0.0", "return {}\n");
    add_dir(project.path(), v1.path(), &BTreeMap::new()).await;
    std::fs::remove_dir_all(cache_dir(project.path())).unwrap();
    let mut out = Vec::new();
    let code = remove(
        project.path(),
        "bookmarks",
        true,
        &BTreeMap::new(),
        &mut out,
    )
    .await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, 2);
    assert!(text.contains("isn't in"), "{text}");
}

#[tokio::test]
async fn a_download_past_the_package_limit_is_refused_while_reading() {
    let chunk = bytes::Bytes::from(vec![0u8; 1024 * 1024]);
    let app = axum::Router::new().route(
        "/big.tar.gz",
        axum::routing::get(move || {
            let chunk = chunk.clone();
            async move {
                use futures_util::StreamExt;
                let stream = futures_util::stream::repeat_with(move || {
                    Ok::<_, std::io::Error>(chunk.clone())
                })
                .take(64);
                axum::body::Body::from_stream(stream)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let found = fetch(&client(), &format!("http://{addr}/big.tar.gz"), None)
        .await
        .unwrap_err();
    assert!(found.contains("larger than"), "{found}");
}
