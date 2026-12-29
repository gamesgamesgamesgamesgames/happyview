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
    }
}
