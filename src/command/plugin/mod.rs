mod install;
mod list;
mod resolve;
mod uninstall;

use anyhow::anyhow;
use camino::{Utf8Path, Utf8PathBuf};
use clap::Parser;

pub(crate) use self::install::{BatchInstallFailure, PluginInstall};
use self::{list::PluginList, resolve::PluginResolve, uninstall::PluginUninstall};
use crate::{
    RoverError, RoverErrorSuggestion, RoverOutput, RoverResult,
    plugin::{
        discovery::{ManifestDirs, project_in_scope},
        manifest::MANIFEST_FILE,
    },
    utils::client::StudioClientConfig,
};

/// Permission to write a plugin lockfile, which only the `rover plugin` verbs
/// that install or remove plugins can grant: a lockfile changes on an
/// explicit install or removal and at no other time.
///
/// Its field is private to this module, so nothing outside it can make one.
/// Commands that install plugins on the fly, such as `rover supergraph
/// compose`, share the installer but not this module, and so cannot write a
/// lockfile by accident.
pub struct LockfileWrite(());

/// Permission to write a manifest, which, like [`LockfileWrite`], only the
/// `rover plugin` verbs that install or remove plugins can grant: a command
/// that only uses plugins never rewrites what its user declared.
pub struct ManifestWrite(());

#[cfg(test)]
impl ManifestWrite {
    /// A permit for tests of the manifest itself, outside this module.
    pub(crate) const fn for_tests() -> Self {
        Self(())
    }
}

#[cfg(test)]
impl LockfileWrite {
    /// A permit for tests of the lockfile itself, outside this module.
    pub(crate) const fn for_tests() -> Self {
        Self(())
    }
}

#[derive(Debug, Parser)]
pub struct Plugins {
    #[clap(subcommand)]
    command: Command,
}

#[derive(Debug, Parser)]
pub enum Command {
    /// Download and install an officially supported plugin
    Install(PluginInstall),

    /// List the plugins installed in this project and globally
    List(PluginList),

    /// Remove installed plugins from this project, or globally
    Uninstall(PluginUninstall),

    /// Re-resolve every plugin `rover.yaml` declares and rebuild the lockfile
    /// from the result
    Resolve(PluginResolve),
}

impl Plugins {
    pub async fn run(
        &self,
        override_install_path: Option<Utf8PathBuf>,
        client_config: StudioClientConfig,
    ) -> RoverResult<RoverOutput> {
        match &self.command {
            Command::Install(command) => command.run(override_install_path, client_config).await,
            Command::List(command) => command.run(override_install_path),
            Command::Uninstall(command) => command.run(override_install_path),
            Command::Resolve(command) => command.run(override_install_path, client_config).await,
        }
    }
}

impl Plugins {
    /// The project manifest this invocation names with `--manifest-path`, made
    /// absolute, if any - the one manifest every section of it is read from
    /// (FR78 of the profile-configuration spec), not only the plugin
    /// declarations.
    pub(crate) fn named_manifest(&self) -> Option<RoverResult<Utf8PathBuf>> {
        match &self.command {
            Command::Install(command) => command.named_manifest(),
            Command::List(command) => command.named_manifest(),
            Command::Uninstall(command) => command.named_manifest(),
            Command::Resolve(command) => command.named_manifest(),
        }
    }
}

/// Why a verb has no level to act on.
#[derive(Debug)]
enum TargetError {
    /// `--manifest-path` names a project while `APOLLO_ROVER_GLOBAL` asks
    /// for the global level alone. Clap refuses the two flags together, so
    /// only the variable gets this far.
    GlobalConflict,
    /// The named manifest's path couldn't be resolved.
    Unresolvable(RoverError),
}

impl TargetError {
    /// This failure as the verb reports it: a conflict in the verb's own
    /// words, `message` with `suggestion`, and anything else as it is.
    fn reported_as(self, message: String, suggestion: String) -> RoverError {
        match self {
            Self::GlobalConflict => {
                let mut err = RoverError::new(anyhow!(message));
                err.set_suggestion(RoverErrorSuggestion::Adhoc(suggestion));
                err
            }
            Self::Unresolvable(err) => err,
        }
    }
}

/// The manifest of the project a verb acts on, or `None` for the global
/// level alone: the `--manifest-path` manifest when one is `named`, none
/// when the global level is asked for, and otherwise the manifest of the
/// project in scope, if there is one.
fn target_manifest(
    named: Option<&Utf8Path>,
    global: bool,
    apollo_home: Option<&Utf8Path>,
) -> Result<Option<Utf8PathBuf>, TargetError> {
    match (named, global) {
        (Some(_), true) => Err(TargetError::GlobalConflict),
        (Some(manifest), false) => absolute_manifest(manifest)
            .map(Some)
            .map_err(TargetError::Unresolvable),
        (None, true) => Ok(None),
        (None, false) => Ok(
            project_in_scope(ManifestDirs::for_this_process(apollo_home))
                .map(|project| project.join(MANIFEST_FILE)),
        ),
    }
}

/// `manifest`, made absolute against the working directory. The one place
/// that happens, so a verb and the settings read from the named manifest
/// always mean the same file.
fn absolute_manifest(manifest: &Utf8Path) -> RoverResult<Utf8PathBuf> {
    let absolute = std::path::absolute(manifest)
        .map_err(|err| anyhow!(err).context(format!("Couldn't find `{manifest}`.")))?;
    Ok(Utf8PathBuf::try_from(absolute).map_err(|err| anyhow!(err))?)
}

#[cfg(test)]
impl Plugins {
    /// The `install` verb this parsed to, for tests comparing the two spellings.
    pub(crate) fn install(&self) -> Option<&PluginInstall> {
        match &self.command {
            Command::Install(command) => Some(command),
            Command::List(_) | Command::Uninstall(_) | Command::Resolve(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use camino::Utf8Path;
    use rstest::rstest;
    use speculoos::prelude::*;

    use super::*;

    /// A relative `--manifest-path` is resolved against the working directory,
    /// and an absolute one is kept as it is - the one resolution the install
    /// and settings resolution share.
    #[rstest]
    #[case::relative("ci/.rover/rover-ci.yaml")]
    #[case::absolute("/srv/app/.rover/rover.yaml")]
    fn a_named_manifest_is_made_absolute(#[case] named: &str) {
        let resolved = absolute_manifest(Utf8Path::new(named)).unwrap();

        let expected = if Utf8Path::new(named).is_absolute() {
            Utf8PathBuf::from(named)
        } else {
            Utf8PathBuf::try_from(std::env::current_dir().unwrap())
                .unwrap()
                .join(named)
        };
        assert_that!(resolved).is_equal_to(expected);
    }
}
