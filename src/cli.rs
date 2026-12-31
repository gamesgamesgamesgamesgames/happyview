//! The `happyview` binary's subcommands. Parsed by hand like this crate's
//! other binaries: there are few of them and none takes more than a path and
//! a repeated flag.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::template::merge::Resolution;

pub const USAGE: &str = "\
usage:
  happyview                                   serve; HAPPYVIEW_PROJECT names a project to serve
  happyview check <root> [--plugin <dir>]... [--json]
                                              build the project at <root> without serving it
  happyview dev <root>                        serve the project at <root> locally, rebuilding on save
  happyview test <root> [--watch] [--plugin <dir>]... [filter]
                                              run the project's *.test.* files
  happyview types <root> [--plugin <dir>]... [--out <dir>]
                                              write editor declarations for the project
  happyview template check <package> [--plugin <dir>]...
                                              check a template package and build it
  happyview template test <package> [--plugin <dir>]... [filter]
                                              run a template package's tests/
  happyview template pack <package> --out <file> [--plugin <dir>]...
                                              check and build a package, write its tar.gz, and print what it holds as JSON
  happyview template add <root> <package|url> [--sha256 <hex>] [--keep|--replace <path>]...
                                              install a template into the project at <root>
  happyview template upgrade <root> <package|url> [--sha256 <hex>] [--keep|--replace|--remove <path>]...
                                              upgrade an installed template to the package given
  happyview template remove <root> <id> [--keep-files] [--keep|--remove <path>]...
                                              take a template out of the project
  happyview template list <root>              list the project's installed templates";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Serve,
    Check(CheckArgs),
    Dev { root: PathBuf },
    Test(TestArgs),
    Types(TypesArgs),
    Template(TemplateCommand),
    Help,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TemplateCommand {
    Check {
        package: PathBuf,
        plugin_dirs: Vec<PathBuf>,
    },
    Test {
        package: PathBuf,
        plugin_dirs: Vec<PathBuf>,
        filter: Option<String>,
    },
    Pack {
        package: PathBuf,
        out: PathBuf,
        plugin_dirs: Vec<PathBuf>,
    },
    Add {
        root: PathBuf,
        package: String,
        sha256: Option<String>,
        resolutions: BTreeMap<String, Resolution>,
    },
    Upgrade {
        root: PathBuf,
        package: String,
        sha256: Option<String>,
        resolutions: BTreeMap<String, Resolution>,
    },
    Remove {
        root: PathBuf,
        id: String,
        keep_files: bool,
        resolutions: BTreeMap<String, Resolution>,
    },
    List {
        root: PathBuf,
    },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CheckArgs {
    pub root: PathBuf,
    /// Plugin directories to load interpreters from, each holding a
    /// `manifest.json`. Empty means `$PLUGIN_DIR`, then the project's own.
    pub plugin_dirs: Vec<PathBuf>,
    /// Print one JSON object, for an editor, instead of lines.
    pub json: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TypesArgs {
    pub root: PathBuf,
    /// As `check`'s: empty means `$PLUGIN_DIR`, then the project's own.
    pub plugin_dirs: Vec<PathBuf>,
    /// Where each language's directory goes. `None` means
    /// `<root>/.happyview/types`.
    pub out: Option<PathBuf>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TestArgs {
    pub root: PathBuf,
    /// Rerun the affected test files whenever the project changes.
    pub watch: bool,
    /// Runs only test files whose path contains this.
    pub filter: Option<String>,
    /// As `check`'s: empty means `$PLUGIN_DIR`, then the project's own.
    pub plugin_dirs: Vec<PathBuf>,
}

/// The subcommand, or a message ending in the usage, ready to print.
pub fn parse<I, S>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    parse_inner(args.into_iter().map(Into::into)).map_err(|message| format!("{message}\n\n{USAGE}"))
}

fn parse_inner(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let Some(command) = args.next() else {
        return Ok(Command::Serve);
    };
    match command.to_string_lossy().as_ref() {
        "check" => {
            let mut check = CheckArgs::default();
            let mut root = None;
            while let Some(arg) = args.next() {
                let text = arg.to_string_lossy().into_owned();
                match text.as_str() {
                    "--plugin" => {
                        let dir = args.next().ok_or("--plugin needs a directory")?;
                        check.plugin_dirs.push(dir.into());
                    }
                    "--json" => check.json = true,
                    flag if flag.starts_with('-') => {
                        return Err(format!("unknown option '{flag}' for check"));
                    }
                    // Paths stay `OsString`s, so a root that isn't UTF-8
                    // still works.
                    _ if root.is_none() => root = Some(PathBuf::from(arg)),
                    _ => {
                        return Err(format!(
                            "check takes one project root; '{text}' is a second"
                        ));
                    }
                }
            }
            check.root = root.ok_or("check needs a project root: happyview check <root>")?;
            Ok(Command::Check(check))
        }
        "test" => {
            let mut test = TestArgs::default();
            let mut root = None;
            while let Some(arg) = args.next() {
                let text = arg.to_string_lossy().into_owned();
                match text.as_str() {
                    "--watch" => test.watch = true,
                    "--plugin" => {
                        let dir = args.next().ok_or("--plugin needs a directory")?;
                        test.plugin_dirs.push(dir.into());
                    }
                    flag if flag.starts_with('-') => {
                        return Err(format!("unknown option '{flag}' for test"));
                    }
                    _ if root.is_none() => root = Some(PathBuf::from(arg)),
                    _ if test.filter.is_none() => test.filter = Some(text),
                    _ => return Err(format!("test takes one filter; '{text}' is a second")),
                }
            }
            test.root = root.ok_or("test needs a project root: happyview test <root>")?;
            Ok(Command::Test(test))
        }
        "types" => {
            let mut types = TypesArgs::default();
            let mut root = None;
            while let Some(arg) = args.next() {
                let text = arg.to_string_lossy().into_owned();
                match text.as_str() {
                    "--plugin" => {
                        let dir = args.next().ok_or("--plugin needs a directory")?;
                        types.plugin_dirs.push(dir.into());
                    }
                    "--out" => {
                        let dir = args.next().ok_or("--out needs a directory")?;
                        types.out = Some(dir.into());
                    }
                    flag if flag.starts_with('-') => {
                        return Err(format!("unknown option '{flag}' for types"));
                    }
                    _ if root.is_none() => root = Some(PathBuf::from(arg)),
                    _ => {
                        return Err(format!(
                            "types takes one project root; '{text}' is a second"
                        ));
                    }
                }
            }
            types.root = root.ok_or("types needs a project root: happyview types <root>")?;
            Ok(Command::Types(types))
        }
        "dev" => {
            let root = args
                .next()
                .ok_or("dev needs a project root: happyview dev <root>")?;
            let text = root.to_string_lossy();
            if text.starts_with('-') {
                return Err(format!("unknown option '{text}' for dev"));
            }
            if let Some(extra) = args.next() {
                return Err(format!(
                    "dev takes one project root; '{}' is a second",
                    extra.to_string_lossy()
                ));
            }
            Ok(Command::Dev {
                root: PathBuf::from(root),
            })
        }
        "template" => parse_template(args).map(Command::Template),
        "-h" | "--help" | "help" => Ok(Command::Help),
        other => Err(format!("unknown command '{other}'")),
    }
}

fn parse_template(mut args: impl Iterator<Item = OsString>) -> Result<TemplateCommand, String> {
    let sub = args
        .next()
        .ok_or("template needs a subcommand: check, test, pack, add, upgrade, remove, or list")?;
    let sub = sub.to_string_lossy().into_owned();
    let mut plugin_dirs = Vec::new();
    let mut sha256 = None;
    let mut out = None;
    let mut keep_files = false;
    let mut resolutions = BTreeMap::new();
    let mut positional: Vec<OsString> = Vec::new();
    let takes = |flag: &str| -> bool {
        match sub.as_str() {
            "check" | "test" => flag == "--plugin",
            "pack" => matches!(flag, "--plugin" | "--out"),
            "add" => matches!(flag, "--sha256" | "--keep" | "--replace"),
            "upgrade" => matches!(flag, "--sha256" | "--keep" | "--replace" | "--remove"),
            "remove" => matches!(flag, "--keep-files" | "--keep" | "--remove"),
            _ => false,
        }
    };
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        if !text.starts_with('-') {
            positional.push(arg);
            continue;
        }
        if !takes(&text) {
            return Err(format!("unknown option '{text}' for template {sub}"));
        }
        let mut value = |what: &str| {
            args.next()
                .map(|v| v.to_string_lossy().into_owned())
                .ok_or_else(|| format!("{text} needs {what}"))
        };
        match text.as_str() {
            "--plugin" => plugin_dirs.push(PathBuf::from(value("a directory")?)),
            "--sha256" => sha256 = Some(value("a hash")?),
            "--out" => out = Some(PathBuf::from(value("a file")?)),
            "--keep-files" => keep_files = true,
            "--keep" | "--replace" | "--remove" => {
                let resolution = match text.as_str() {
                    "--keep" => Resolution::Keep,
                    "--replace" => Resolution::Replace,
                    _ => Resolution::Remove,
                };
                resolutions.insert(value("a project path")?, resolution);
            }
            _ => unreachable!("checked by takes"),
        }
    }
    let mut positional = positional.into_iter();
    let mut next = |what: &str| {
        positional
            .next()
            .ok_or_else(|| format!("template {sub} needs {what}"))
    };
    let command = match sub.as_str() {
        "check" => TemplateCommand::Check {
            package: next("a package: happyview template check <package>")?.into(),
            plugin_dirs,
        },
        "test" => TemplateCommand::Test {
            package: next("a package: happyview template test <package>")?.into(),
            plugin_dirs,
            filter: positional.next().map(|f| f.to_string_lossy().into_owned()),
        },
        "pack" => TemplateCommand::Pack {
            package: next("a package: happyview template pack <package> --out <file>")?.into(),
            out: out.ok_or("template pack needs --out <file>")?,
            plugin_dirs,
        },
        "add" | "upgrade" => {
            let root = next("a project root and a package")?.into();
            let package = next("a package")?.to_string_lossy().into_owned();
            if sub == "add" {
                TemplateCommand::Add {
                    root,
                    package,
                    sha256,
                    resolutions,
                }
            } else {
                TemplateCommand::Upgrade {
                    root,
                    package,
                    sha256,
                    resolutions,
                }
            }
        }
        "remove" => TemplateCommand::Remove {
            root: next("a project root and a template id")?.into(),
            id: next("a template id")?.to_string_lossy().into_owned(),
            keep_files,
            resolutions,
        },
        "list" => TemplateCommand::List {
            root: next("a project root: happyview template list <root>")?.into(),
        },
        other => return Err(format!("unknown template subcommand '{other}'")),
    };
    if let Some(extra) = positional.next() {
        return Err(format!(
            "template {sub} got one argument too many: '{}'",
            extra.to_string_lossy()
        ));
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().copied())
    }

    #[test]
    fn types_takes_a_root_plugins_and_an_output() {
        assert_eq!(
            parse_args(&["types", "app", "--plugin", "p/lua", "--out", "o"]),
            Ok(Command::Types(TypesArgs {
                root: "app".into(),
                plugin_dirs: vec!["p/lua".into()],
                out: Some("o".into()),
            }))
        );
        assert!(
            parse_args(&["types"])
                .unwrap_err()
                .contains("happyview types <root>")
        );
        assert!(
            parse_args(&["types", "a", "b"])
                .unwrap_err()
                .contains("'b' is a second")
        );
        assert!(
            parse_args(&["types", "a", "--out"])
                .unwrap_err()
                .contains("--out needs a directory")
        );
    }

    #[test]
    fn template_check_and_test_take_a_package_and_plugins() {
        assert_eq!(
            parse_args(&["template", "check", "pkg", "--plugin", "p/lua"]),
            Ok(Command::Template(TemplateCommand::Check {
                package: "pkg".into(),
                plugin_dirs: vec!["p/lua".into()],
            }))
        );
        assert_eq!(
            parse_args(&["template", "test", "pkg", "list"]),
            Ok(Command::Template(TemplateCommand::Test {
                package: "pkg".into(),
                plugin_dirs: vec![],
                filter: Some("list".into()),
            }))
        );
        assert_eq!(
            parse_args(&[
                "template", "pack", "pkg", "--out", "p.tar.gz", "--plugin", "p/ts"
            ]),
            Ok(Command::Template(TemplateCommand::Pack {
                package: "pkg".into(),
                out: "p.tar.gz".into(),
                plugin_dirs: vec!["p/ts".into()],
            }))
        );
        assert!(
            parse_args(&["template", "pack", "pkg"])
                .unwrap_err()
                .contains("needs --out")
        );
        assert!(
            parse_args(&["template"])
                .unwrap_err()
                .contains("needs a subcommand")
        );
        assert!(
            parse_args(&["template", "check"])
                .unwrap_err()
                .contains("needs a package")
        );
        assert!(
            parse_args(&["template", "check", "a", "b"])
                .unwrap_err()
                .contains("one argument too many")
        );
        assert!(
            parse_args(&["template", "nope"])
                .unwrap_err()
                .contains("unknown template subcommand 'nope'")
        );
    }

    #[test]
    fn template_add_upgrade_and_remove_take_their_choices() {
        assert_eq!(
            parse_args(&[
                "template",
                "add",
                "app",
                "pkg.tar.gz",
                "--sha256",
                "ab",
                "--keep",
                "src/a.lua",
                "--replace",
                "src/b.lua",
            ]),
            Ok(Command::Template(TemplateCommand::Add {
                root: "app".into(),
                package: "pkg.tar.gz".into(),
                sha256: Some("ab".into()),
                resolutions: BTreeMap::from([
                    ("src/a.lua".to_string(), Resolution::Keep),
                    ("src/b.lua".to_string(), Resolution::Replace),
                ]),
            }))
        );
        assert_eq!(
            parse_args(&["template", "remove", "app", "bookmarks", "--keep-files"]),
            Ok(Command::Template(TemplateCommand::Remove {
                root: "app".into(),
                id: "bookmarks".into(),
                keep_files: true,
                resolutions: BTreeMap::new(),
            }))
        );
        assert_eq!(
            parse_args(&["template", "list", "app"]),
            Ok(Command::Template(TemplateCommand::List {
                root: "app".into()
            }))
        );
        assert!(
            parse_args(&["template", "add", "app", "pkg", "--remove", "x"])
                .unwrap_err()
                .contains("unknown option '--remove' for template add")
        );
        assert!(
            parse_args(&["template", "upgrade", "app"])
                .unwrap_err()
                .contains("needs a package")
        );
        assert!(
            parse_args(&["template", "add", "app", "pkg", "--keep"])
                .unwrap_err()
                .contains("--keep needs a project path")
        );
    }

    #[test]
    fn no_arguments_serves() {
        assert_eq!(parse_args(&[]), Ok(Command::Serve));
    }

    #[test]
    fn check_takes_a_root_and_plugin_directories() {
        assert_eq!(
            parse_args(&["check", "app", "--plugin", "p/lua", "--plugin", "p/ts"]),
            Ok(Command::Check(CheckArgs {
                root: "app".into(),
                plugin_dirs: vec!["p/lua".into(), "p/ts".into()],
                json: false,
            }))
        );
        assert_eq!(
            parse_args(&["check", "--json", "app"]),
            Ok(Command::Check(CheckArgs {
                root: "app".into(),
                plugin_dirs: vec![],
                json: true,
            }))
        );
    }

    #[test]
    fn mistakes_are_named() {
        assert!(parse_args(&["check"]).unwrap_err().contains("project root"));
        assert!(
            parse_args(&["check", "a", "b"])
                .unwrap_err()
                .contains("'b'")
        );
        assert!(
            parse_args(&["check", "a", "--plugin"])
                .unwrap_err()
                .contains("--plugin")
        );
        assert!(
            parse_args(&["check", "a", "--watch"])
                .unwrap_err()
                .contains("--watch")
        );
        let err = parse_args(&["serve"]).unwrap_err();
        assert!(err.contains("'serve'"), "{err}");
        assert!(err.ends_with(USAGE), "the message carries the usage: {err}");
        assert_eq!(parse_args(&["--help"]), Ok(Command::Help));
    }

    #[test]
    fn test_takes_a_root_watch_a_filter_and_plugins() {
        assert_eq!(
            parse_args(&["test", "app", "--watch", "format", "--plugin", "p/lua"]),
            Ok(Command::Test(TestArgs {
                root: "app".into(),
                watch: true,
                filter: Some("format".into()),
                plugin_dirs: vec!["p/lua".into()],
            }))
        );
        assert_eq!(
            parse_args(&["test", "app"]),
            Ok(Command::Test(TestArgs {
                root: "app".into(),
                ..TestArgs::default()
            }))
        );
    }

    #[test]
    fn test_refuses_a_missing_root_a_second_filter_and_an_unknown_flag() {
        assert!(parse_args(&["test"]).unwrap_err().contains("project root"));
        assert!(
            parse_args(&["test", "app", "a", "b"])
                .unwrap_err()
                .contains("one filter")
        );
        assert!(
            parse_args(&["test", "app", "--nope"])
                .unwrap_err()
                .contains("--nope")
        );
    }

    #[test]
    fn parses_dev_with_a_root() {
        assert_eq!(
            parse_args(&["dev", "./app"]),
            Ok(Command::Dev {
                root: PathBuf::from("./app")
            })
        );
    }

    #[test]
    fn dev_needs_exactly_one_root() {
        let err = parse_args(&["dev"]).unwrap_err();
        assert!(err.starts_with("dev needs a project root"), "{err}");
        assert!(
            err.ends_with(USAGE),
            "the usage comes with the error: {err}"
        );
        assert!(parse_args(&["dev", "a", "b"]).unwrap_err().contains("'b'"));
        assert!(
            parse_args(&["dev", "--watch"])
                .unwrap_err()
                .contains("unknown option '--watch' for dev")
        );
    }
}
