//! The `happyview template` subcommands.

use std::io::Write;

use crate::cli::TemplateCommand;

pub async fn run(command: TemplateCommand, out: &mut (dyn Write + Send)) -> u8 {
    match command {
        TemplateCommand::Check {
            package,
            plugin_dirs,
        } => super::check::run(&package, &plugin_dirs, out).await,
        TemplateCommand::Test {
            package,
            plugin_dirs,
            filter,
        } => super::check::test(&package, &plugin_dirs, filter, out).await,
        TemplateCommand::Pack {
            package,
            out: file,
            plugin_dirs,
        } => super::check::pack(&package, &file, &plugin_dirs, out).await,
        TemplateCommand::Add {
            root,
            package,
            sha256,
            resolutions,
        } => {
            let origin = super::local::Origin::parse(&package);
            super::local::add(&root, &origin, sha256.as_deref(), &resolutions, out).await
        }
        TemplateCommand::Upgrade {
            root,
            package,
            sha256,
            resolutions,
        } => {
            let origin = super::local::Origin::parse(&package);
            super::local::upgrade(&root, &origin, sha256.as_deref(), &resolutions, out).await
        }
        TemplateCommand::Remove {
            root,
            id,
            keep_files,
            resolutions,
        } => super::local::remove(&root, &id, keep_files, &resolutions, out).await,
        TemplateCommand::List { root } => super::local::list(&root, out),
    }
}
