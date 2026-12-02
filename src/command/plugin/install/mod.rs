mod batch;
mod declare;
mod in_scope;
mod output;
mod project_root;

use anyhow::anyhow;
use binstall::Installer;
use camino::{Utf8Path, Utf8PathBuf};
use clap::Parser;
use rover_print::{print::Print, style::StyledText};

pub(crate) use self::batch::BatchInstallFailure;
pub(super) use self::batch::{Tally, dropped_json};
use self::{
    declare::Declaring,
    in_scope::{InScope, nothing_to_install},
    output::PluginInstallOutput,
    project_root::NewProjectRoot,
};
use super::{LockfileWrite, absolute_manifest, target_manifest};
use crate::{
    PKG_NAME, RoverError, RoverErrorSuggestion, RoverOutput, RoverResult,
    command::install::{Plugin, PluginInstaller, PluginProvenance, PluginSource, installer},
    options::LicenseAccepter,
    plugin::{
        error::{DownloadControl, RequestOrigin},
        layering::LayeredDeclarations,
        lockfile::{LOCKFILE, LockedPlugin, PluginLockfile},
        precedence::{self, PluginRequest, RequestInputs},
    },
    utils::{GLOBAL_ENV, client::StudioClientConfig},
};

#[derive(Debug, Parser)]
pub struct PluginInstall {
    /// The plugins to install, each as `<NAME>@<VERSION>`, e.g. `supergraph@=2.9.3` or
    /// `router@2`. Leave them out to install every plugin in scope
    ///
    /// Without them, every plugin the lockfile in scope records is installed
    /// at exactly the version it records, without asking the plugin registry,
    /// and every plugin the manifest declares that the lockfile doesn't
    /// record yet is installed and recorded too.
    #[arg(value_name = "NAME@VERSION")]
    pub(crate) plugins: Vec<Plugin>,

    /// Overwrite any existing binary without prompting for confirmation.
    #[arg(long = "force", short = 'f')]
    pub(crate) force: bool,

    /// Never download: use the plugin if it's already installed, and fail,
    /// naming it, if it isn't.
    ///
    /// Set the `APOLLO_ROVER_NO_DOWNLOAD` environment variable (to `1` or `true`)
    /// to do the same. Neither this nor `--skip-update` implies the other.
    #[arg(long = "no-download")]
    pub(crate) no_download: bool,

    /// Install the named plugins without recording them: neither `rover.yaml`
    /// nor `plugin-versions.lock` changes.
    ///
    /// A plugin installed this way is still used, listed, and uninstalled like
    /// any other. Name at least one plugin with it.
    #[arg(long = "no-save", requires = "plugins")]
    pub(crate) no_save: bool,

    /// Install into the global install root, shared by every project, even
    /// inside a project that has its own.
    ///
    /// Set the `APOLLO_ROVER_GLOBAL` environment variable (to `1` or `true`)
    /// to do the same.
    #[arg(long = "global", short = 'g')]
    pub(crate) global: bool,

    /// Install into the project whose manifest this is, rather than the one
    /// found by searching up from the working directory.
    ///
    /// The project's plugins go in a `bin/` directory beside the manifest, and
    /// its lockfile is `plugin-versions.lock` there too. A manifest that doesn't
    /// exist yet is created, along with the rest of the project and a
    /// `.gitignore` that keeps `bin/` out of version control.
    #[arg(
        long = "manifest-path",
        short = 'm',
        value_name = "FILE",
        conflicts_with = "global"
    )]
    pub(crate) manifest_path: Option<Utf8PathBuf>,

    #[clap(flatten)]
    pub(crate) elv2_license_accepter: LicenseAccepter,

    /// Record what is installed in the lockfile alone, never in
    /// `rover.yaml`, as the deprecated `rover install --plugin` always has:
    /// scripts written for it don't expect Rover to edit a file people write
    /// by hand.
    #[arg(skip)]
    pub(crate) without_declaring: bool,
}

impl PluginInstall {
    pub async fn run(
        &self,
        override_install_path: Option<Utf8PathBuf>,
        client_config: StudioClientConfig,
    ) -> RoverResult<RoverOutput> {
        reject_repeated_plugins(&self.plugins)?;
        let project_manifest = self.project_manifest(override_install_path.as_deref())?;
        let make_installer = || -> RoverResult<Installer> {
            let mut rover_installer =
                installer(PKG_NAME, self.force, override_install_path.clone())?;
            rover_installer.install_root = project_manifest
                .as_deref()
                .and_then(Utf8Path::parent)
                .map(Utf8Path::to_path_buf);
            Ok(rover_installer)
        };
        let rover_installer = make_installer()?;
        // Only a named manifest makes a project root where there was none.
        let new_root = project_manifest
            .as_deref()
            .filter(|_| self.manifest_path.is_some())
            .and_then(NewProjectRoot::for_manifest);
        if self.no_save
            && let Some(manifest) = project_manifest.as_deref().filter(|_| new_root.is_some())
        {
            return Err(unsaved_new_project(manifest));
        }
        // An install that records nothing has no use for what is recorded.
        let level = recording_level(&rover_installer)?.filter(|_| !self.no_save);
        // Read before installing, so that a lockfile this can't update
        // stops the install rather than leaving a plugin it doesn't record,
        // and a manifest asking for a redirected install root stops it
        // rather than see the plugin put somewhere it didn't ask for. An
        // install into `node_modules/.bin` is no level's and records nothing,
        // but a bare one still installs from the global level, and fails as
        // a named install does when there is no home to find it in.
        let read_from = match (&level, self.plugins.is_empty()) {
            (Some(level), _) => Some(level.clone()),
            (None, true) => Some(rover_installer.get_base_dir_path()?),
            (None, false) => None,
        };
        let in_scope = read_from
            .map(|dir| InScope::load(dir, project_manifest.as_deref()))
            .transpose()?;

        // Each request, with whether to record what it installs.
        let installs = if self.plugins.is_empty() {
            in_scope
                .as_ref()
                .ok_or_else(|| nothing_to_install(None))?
                .requests()?
        } else {
            // A plugin named on the command line is the most specific source
            // on the ladder every plugin-using command shares, so nothing
            // below it is consulted. It is never pinned by a lockfile
            // either: a plugin named on the command line is resolved afresh.
            self.plugins
                .iter()
                .map(|named| {
                    let request = precedence::resolve(
                        named.name(),
                        RequestInputs::new(named.request())
                            .with_override(Some((named.request(), RequestOrigin::PluginArgument))),
                        &LayeredDeclarations::default(),
                    );
                    (request, true)
                })
                .collect()
        };
        // Only a plugin named on the command line is declared: one installed
        // because it's in scope is declared already, or locked without being
        // declared, and stays that way.
        let declaring = level
            .as_deref()
            .filter(|_| !self.plugins.is_empty() && !self.without_declaring)
            .map(|level| Declaring::at(level, project_manifest.as_deref()));
        if let Some(declaring) = &declaring {
            declaring.check(
                installs
                    .iter()
                    .map(|(request, _)| (request.plugin, &request.request)),
            )?;
        }
        let plugins = installs
            .iter()
            .map(|(request, _)| Plugin::from_request(request.plugin, &request.request))
            .collect::<Result<Vec<_>, _>>()?;
        // Whatever the requests came from: the argument, the manifest, or the lockfile. Before
        // the license prompt, so nothing is asked for or downloaded on the way to refusing.
        for plugin in &plugins {
            plugin.reject_unsupported()?;
        }
        if plugins.iter().any(Plugin::requires_elv2_license) {
            self.elv2_license_accepter
                .require_elv2_license(&client_config)?;
        }

        // Every plugin is attempted, whatever happens to the others, so a
        // re-run has only the failures left to do. A batch reports each
        // failure as it happens, since only the first can be the command's
        // error.
        let batch = plugins.len() > 1;
        let stderr = rover_print::print::stderr::default();
        let attempted = async {
            let mut installed = Vec::new();
            let mut failed = Vec::new();
            for ((request, record), plugin) in installs.iter().zip(&plugins) {
                let outcome =
                    PluginInstaller::new(client_config.clone(), make_installer()?, self.force)
                        .requested_by(request.origin())
                        .without_downloads(self.download_control())
                        .install(plugin)
                        .await;
                let provenance = match outcome {
                    Ok(provenance) => provenance,
                    Err(err) => {
                        if batch {
                            stderr.print(&StyledText::plain(err.to_string().trim_end()));
                        }
                        failed.push((request.plugin, err));
                        continue;
                    }
                };
                let declared = match &level {
                    Some(level) if *record => {
                        self.record(level, request, &provenance, declaring.as_ref())?
                    }
                    _ => None,
                };
                // A download has already reported itself; anything else would
                // otherwise succeed in silence, which reads as though nothing
                // happened.
                if let Some(message) = provenance.install_confirmation() {
                    stderr.print(&StyledText::plain(message));
                }
                if let Some(message) = declared {
                    stderr.print(&StyledText::plain(message));
                }
                installed.push(provenance);
            }
            Ok((installed, failed))
        }
        .await;
        // A project root is made only for a plugin installed into it, and an
        // install that put nothing there leaves no half-made one behind.
        let (installed, failed) = match (attempted, new_root) {
            (Ok((installed, failed)), Some(new_root)) if !installed.is_empty() => {
                new_root.create()?;
                (installed, failed)
            }
            (Ok(attempted), new_root) => {
                if let Some(new_root) = new_root {
                    new_root.abandon();
                }
                attempted
            }
            (Err(err), new_root) => {
                if let Some(new_root) = new_root {
                    new_root.abandon();
                }
                return Err(err);
            }
        };
        if batch {
            match BatchInstallFailure::new(installed.clone(), failed) {
                Some(failure) => return Err(RoverError::new(failure)),
                None => stderr.print(&StyledText::plain(
                    Tally::of(&installed, Vec::new()).to_string(),
                )),
            }
        } else if let Some((_, failure)) = failed.into_iter().next() {
            return Err(failure);
        }

        Ok(RoverOutput::CliOutput(Box::new(PluginInstallOutput {
            plugins: installed,
        })))
    }

    /// Record in `level`'s lockfile that `request` installed `installed`,
    /// leaving every other plugin's entry as it was, and declare `request` in
    /// the manifest `declaring` names, if any. Returns what to tell the user
    /// about the declaration, when it changed the manifest.
    ///
    /// The declaration is written only alongside the lockfile entry: a
    /// plugin declared but not locked is drift every plugin-using command
    /// refuses to run with.
    fn record(
        &self,
        level: &Utf8Path,
        request: &PluginRequest,
        installed: &PluginProvenance,
        declaring: Option<&Declaring>,
    ) -> RoverResult<Option<String>> {
        // With downloads disabled, a floating request was resolved against
        // nothing: the newest release on disk is not what it resolves to, and
        // locking it would say so. An exact request needs no resolving.
        let resolved = self.download_control().is_none() || !request.request.is_floating();
        if !resolved || !belongs_in_lockfile(installed, level) {
            return Ok(None);
        }
        let path = level.join(LOCKFILE);
        // Read again rather than reuse the first read: another install may
        // have recorded a plugin while this one downloaded.
        PluginLockfile::load(&path)?
            .unwrap_or_default()
            .with(LockedPlugin {
                name: request.plugin,
                requested: request.request.clone(),
                resolved: installed.version.clone(),
                checksum: None,
            })
            .write(&path, &LockfileWrite(()))?;
        declaring
            .map(|declaring| declaring.declare(request.plugin, &request.request))
            .transpose()
            .map(Option::flatten)
    }

    /// The manifest of the project this installs into, or `None` to install
    /// globally. The project's install root is the directory holding it.
    ///
    /// That is the `--manifest-path` manifest when one is named (FR25), none
    /// when a global install is asked for (FR24), and otherwise the manifest
    /// of the project in scope, if there is one (FR23).
    fn project_manifest(&self, apollo_home: Option<&Utf8Path>) -> RoverResult<Option<Utf8PathBuf>> {
        target_manifest(self.manifest_path.as_deref(), self.global(), apollo_home).map_err(|err| {
            err.reported_as(
                format!(
                    "`--manifest-path` names a project to install into, but `{GLOBAL_ENV}` \
                         asks for a global install."
                ),
                format!(
                    "Unset `{GLOBAL_ENV}` to install into the project, or drop \
                         `--manifest-path` to install globally."
                ),
            )
        })
    }

    /// The manifest `--manifest-path` names, made absolute against the working
    /// directory, or `None` without the flag. The one place that happens, so
    /// the install and settings resolution (FR78 of the profile-configuration
    /// spec) always mean the same file.
    pub(crate) fn named_manifest(&self) -> Option<RoverResult<Utf8PathBuf>> {
        self.manifest_path.as_deref().map(absolute_manifest)
    }

    /// Whether this install goes to the global level whatever project is in
    /// scope: by the flag, or its environment variable.
    fn global(&self) -> bool {
        self.global || crate::utils::global_install()
    }

    /// What forbids this install from downloading, if anything does: the
    /// flag, or failing that, its environment variable.
    fn download_control(&self) -> Option<DownloadControl> {
        if self.no_download {
            Some(DownloadControl::NoDownloadFlag)
        } else if crate::utils::no_download() {
            Some(DownloadControl::NoDownloadEnvVar)
        } else {
            None
        }
    }
}

/// Refuse a plugin named more than once, before anything is installed: a
/// level's lockfile records one release per plugin, so the later request
/// would silently replace the earlier one's record.
fn reject_repeated_plugins(plugins: &[Plugin]) -> RoverResult<()> {
    let mut seen = Vec::new();
    for plugin in plugins {
        let name = plugin.name();
        if seen.contains(&name) {
            let mut err = RoverError::new(anyhow!("`{name}` is named more than once."))
                .with_skip_printing_cause();
            err.set_suggestion(RoverErrorSuggestion::Adhoc(
                "Name each plugin once.".to_string(),
            ));
            return Err(err);
        }
        seen.push(name);
    }
    Ok(())
}

/// Why `--no-save` can't install into the project whose manifest, `manifest`,
/// doesn't exist yet: the project would be created with nothing in it.
fn unsaved_new_project(manifest: &Utf8Path) -> RoverError {
    let mut err = RoverError::new(anyhow!(
        "`{manifest}` doesn't exist, and `--no-save` won't create it."
    ))
    .with_skip_printing_cause();
    err.set_suggestion(RoverErrorSuggestion::Adhoc(
        "Drop `--no-save` to create the project, or name a `rover.yaml` that exists.".to_string(),
    ));
    err
}

/// The level whose lockfile an install through `installer` records, or `None`
/// when plugins are going somewhere that is no level's.
///
/// That is the installer's install root when it has one, which is the project
/// in scope, and otherwise the global level, unless
/// `APOLLO_NODE_MODULES_BIN_DIR` sends plugins into an npm package's
/// `node_modules/.bin`. An install there needs no home directory, so none is
/// looked for, and no lockfile is read.
pub(super) fn recording_level(installer: &Installer) -> RoverResult<Option<Utf8PathBuf>> {
    let bin_dir = installer.bin_dir_location()?;
    if bin_dir.file_name() != Some("bin") {
        return Ok(None);
    }
    let level = installer.get_base_dir_path()?;
    Ok((bin_dir.parent() == Some(&level)).then_some(level))
}

/// Whether `installed` belongs in `level`'s lockfile.
///
/// Only a plugin in the level's own `bin` directory does.
/// `APOLLO_NODE_MODULES_BIN_DIR` sends plugins into an npm package's
/// `node_modules/.bin` instead, which is no level's, and which the global
/// lockfile must not claim to record. Nor does a fallback to a release already
/// installed when the registry couldn't be reached: nothing was resolved, and
/// locking it would pass off a stale release as what the request resolves to.
pub(super) fn belongs_in_lockfile(installed: &PluginProvenance, level: &Utf8Path) -> bool {
    installed.source != PluginSource::Fallback
        && installed.path.parent() == Some(&level.join("bin"))
}

#[cfg(test)]
mod tests {
    use camino::Utf8Path;
    use rstest::rstest;
    use semver::Version;
    use speculoos::prelude::*;

    use super::*;
    use crate::command::install::PluginLevel;

    const IN_BIN: &str = "/home/me/.rover/bin/supergraph-v2.9.3";

    /// The plugins `rover plugin install <args>` names, as `<name>@<request>`.
    fn named(args: &[&str]) -> Vec<String> {
        PluginInstall::try_parse_from(["install"].iter().chain(args))
            .unwrap()
            .plugins
            .iter()
            .map(|plugin| format!("{}@{}", plugin.name(), plugin.request()))
            .collect()
    }

    #[rstest]
    #[case::none(&[], &[])]
    #[case::one(&["supergraph@=2.9.3"], &["supergraph@=2.9.3"])]
    #[case::several_in_the_order_given(
        &["router@2", "supergraph@=2.9.3", "apollo-mcp-server@latest"],
        &["router@2", "supergraph@=2.9.3", "apollo-mcp-server@latest"]
    )]
    fn any_number_of_plugins_can_be_named(#[case] args: &[&str], #[case] expected: &[&str]) {
        assert_that!(named(args))
            .is_equal_to(expected.iter().map(ToString::to_string).collect::<Vec<_>>());
    }

    #[rstest]
    #[case::the_same_request(&["router@2", "router@2"], "router")]
    #[case::different_requests(&["supergraph@=2.9.3", "router@2", "router@=2.1.0"], "router")]
    fn a_plugin_named_twice_is_refused(#[case] args: &[&str], #[case] plugin: &str) {
        let install = PluginInstall::try_parse_from(["install"].iter().chain(args)).unwrap();

        // Without styling, which depends on the terminal the tests run in.
        let refused = reject_repeated_plugins(&install.plugins)
            .map_err(|err| console::strip_ansi_codes(&err.to_string()).into_owned());

        assert_that!(refused).is_equal_to(Err(format!(
            "error: `{plugin}` is named more than once.\n        Name each plugin once.\n"
        )));
    }

    #[test]
    fn no_save_into_a_project_that_does_not_exist_says_how_to_go_on() {
        let refused = unsaved_new_project(Utf8Path::new("/work/app/.rover/rover.yaml"));

        // Without styling, which depends on the terminal the tests run in.
        assert_that!(console::strip_ansi_codes(&refused.to_string()).into_owned()).is_equal_to(
            "error: `/work/app/.rover/rover.yaml` doesn't exist, and `--no-save` won't create \
             it.\n        Drop `--no-save` to create the project, or name a `rover.yaml` that \
             exists.\n"
                .to_string(),
        );
    }

    #[rstest]
    #[case::with_a_plugin(&["router@2", "--no-save"], true)]
    #[case::without(&["router@2"], false)]
    fn no_save_is_accepted_with_a_plugin_named(#[case] args: &[&str], #[case] no_save: bool) {
        let install = PluginInstall::try_parse_from(["install"].iter().chain(args)).unwrap();

        assert_that!(install.no_save).is_equal_to(no_save);
    }

    #[test]
    fn distinct_plugins_are_accepted() {
        let install =
            PluginInstall::try_parse_from(["install", "router@2", "supergraph@2"]).unwrap();

        assert_that!(reject_repeated_plugins(&install.plugins).map_err(|err| err.to_string()))
            .is_equal_to(Ok(()));
    }

    #[rstest]
    #[case::downloaded_into_the_levels_bin_directory(IN_BIN, PluginSource::Downloaded, true)]
    #[case::already_installed_there(IN_BIN, PluginSource::Installed, true)]
    #[case::a_fallback_to_an_installed_release(IN_BIN, PluginSource::Fallback, false)]
    #[case::node_modules(
        "/work/app/node_modules/.bin/supergraph-v2.9.3",
        PluginSource::Downloaded,
        false
    )]
    #[case::another_level(
        "/elsewhere/.rover/bin/supergraph-v2.9.3",
        PluginSource::Downloaded,
        false
    )]
    #[case::below_the_bin_directory(
        "/home/me/.rover/bin/old/supergraph-v2.9.3",
        PluginSource::Downloaded,
        false
    )]
    fn only_a_plugin_installed_into_the_level_is_recorded(
        #[case] path: &str,
        #[case] source: PluginSource,
        #[case] recorded: bool,
    ) {
        let installed = PluginProvenance::new(
            "supergraph",
            Version::new(2, 9, 3),
            source,
            PluginLevel::Global,
            path.into(),
        );

        assert_that!(belongs_in_lockfile(
            &installed,
            Utf8Path::new("/home/me/.rover")
        ))
        .is_equal_to(recorded);
    }
}
