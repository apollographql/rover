//! `rover plugin resolve`: rebuilding a level's lockfile from what its
//! `rover.yaml` declares, as `npm install` rebuilds `package-lock.json` from
//! `package.json`.

mod output;

use anyhow::anyhow;
use camino::{Utf8Path, Utf8PathBuf};
use clap::Parser;
use rover_print::{
    print::{Print, PrintExt},
    style::StyledText,
};

use self::output::PluginResolveOutput;
use super::{
    LockfileWrite, absolute_manifest,
    install::{BatchInstallFailure, Tally, belongs_in_lockfile, recording_level},
    target_manifest,
};
use crate::{
    PKG_NAME, RoverError, RoverErrorSuggestion, RoverOutput, RoverResult,
    command::install::{Plugin, PluginInstaller, PluginProvenance, installer},
    options::LicenseAccepter,
    plugin::{
        error::RequestOrigin,
        lockfile::{LOCKFILE, LockedPlugin, PluginLockfile},
        manifest::{MANIFEST_FILE, RoverManifest},
        version::{PluginName, VersionRequest},
    },
    utils::{GLOBAL_ENV, NO_DOWNLOAD_ENV, client::StudioClientConfig},
};

#[derive(Debug, Parser)]
pub struct PluginResolve {
    /// Resolve the global install root's `rover.yaml`, even inside a project
    /// that has its own.
    ///
    /// Set the `APOLLO_ROVER_GLOBAL` environment variable (to `1` or `true`)
    /// to do the same.
    #[arg(long = "global", short = 'g')]
    global: bool,

    /// Resolve the project whose manifest this is, rather than the one found
    /// by searching up from the working directory.
    #[arg(
        long = "manifest-path",
        short = 'm',
        value_name = "FILE",
        conflicts_with = "global"
    )]
    manifest_path: Option<Utf8PathBuf>,

    #[clap(flatten)]
    elv2_license_accepter: LicenseAccepter,
}

/// The level a resolve rebuilds the lockfile of.
struct Target {
    /// The directory holding the level's lockfile and `bin/`.
    dir: Utf8PathBuf,
    manifest: Utf8PathBuf,
    project: bool,
}

impl Target {
    /// The level's `rover.yaml`, as a message names it.
    fn manifest_name(&self) -> String {
        if self.project {
            format!("this project's `{MANIFEST_FILE}`")
        } else {
            format!("the global `{MANIFEST_FILE}`")
        }
    }
}

impl PluginResolve {
    pub async fn run(
        &self,
        override_install_path: Option<Utf8PathBuf>,
        client_config: StudioClientConfig,
    ) -> RoverResult<RoverOutput> {
        if crate::utils::no_download() {
            return Err(downloads_disabled());
        }
        let project_manifest = target_manifest(
            self.manifest_path.as_deref(),
            self.global || crate::utils::global_install(),
            override_install_path.as_deref(),
        )
        .map_err(|err| {
            err.reported_as(
                format!(
                    "`--manifest-path` names a project to resolve, but `{GLOBAL_ENV}` asks for \
                     the global level."
                ),
                format!(
                    "Unset `{GLOBAL_ENV}` to resolve the project, or drop `--manifest-path` to \
                     resolve the global level."
                ),
            )
        })?;
        let make_installer = || {
            let mut rover_installer = installer(PKG_NAME, false, override_install_path.clone())?;
            rover_installer.install_root = project_manifest
                .as_deref()
                .and_then(Utf8Path::parent)
                .map(Utf8Path::to_path_buf);
            RoverResult::Ok(rover_installer)
        };
        let rover_installer = make_installer()?;
        let Some(dir) = recording_level(&rover_installer)? else {
            return Err(no_level());
        };
        let target = Target {
            manifest: project_manifest
                .clone()
                .unwrap_or_else(|| dir.join(MANIFEST_FILE)),
            project: project_manifest.is_some(),
            dir,
        };

        // Read before installing, so a file this can't use stops it before
        // anything downloads. A lockfile that has drifted from its manifest
        // is no obstacle: rebuilding it is how drift is fixed.
        let lockfile_path = target.dir.join(LOCKFILE);
        let locked = PluginLockfile::load(&lockfile_path)?.unwrap_or_default();
        let declared: Vec<(PluginName, VersionRequest)> = RoverManifest::load(&target.manifest)?
            .map(|manifest| {
                manifest
                    .plugins
                    .iter()
                    .map(|(plugin, declaration)| (plugin, declaration.request.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let plugins = declared
            .iter()
            .map(|(plugin, request)| Plugin::from_request(*plugin, request))
            .collect::<Result<Vec<_>, _>>()?;
        for plugin in &plugins {
            plugin.reject_unsupported()?;
        }
        if plugins.iter().any(Plugin::requires_elv2_license) {
            self.elv2_license_accepter
                .require_elv2_license(&client_config)?;
        }

        let stderr = rover_print::print::stderr::default();
        if declared.is_empty() {
            stderr.print(&StyledText::plain(format!(
                "No plugins are declared in {}.",
                target.manifest_name()
            )));
        }

        // Every plugin is attempted, whatever happens to the others, and one
        // that fails keeps the entry it had, so a re-run has only the
        // failures left to do.
        let batch = plugins.len() > 1;
        let mut rebuilt = PluginLockfile::default();
        let mut installed = Vec::new();
        let mut failed = Vec::new();
        for ((plugin_name, request), plugin) in declared.iter().zip(&plugins) {
            let outcome = PluginInstaller::new(client_config.clone(), make_installer()?, false)
                .requested_by(Some(RequestOrigin::Manifest))
                .without_fallback()
                .install(plugin)
                .await;
            let provenance = match outcome {
                Ok(provenance) => provenance,
                Err(err) => {
                    if batch {
                        stderr.print(&StyledText::plain(err.to_string().trim_end()));
                    }
                    if let Some(entry) = locked.get(*plugin_name) {
                        rebuilt = rebuilt.with(entry.clone());
                    }
                    failed.push((*plugin_name, err));
                    continue;
                }
            };
            if let Some(message) = provenance.install_confirmation() {
                stderr.print(&StyledText::plain(message));
            }
            if belongs_in_lockfile(&provenance, &target.dir) {
                let was = locked.get(*plugin_name).map(|entry| &entry.resolved);
                if was != Some(&provenance.version) {
                    stderr.print(&StyledText::plain(locked_message(
                        *plugin_name,
                        &provenance,
                        was,
                    )));
                }
                rebuilt = rebuilt.with(LockedPlugin {
                    name: *plugin_name,
                    requested: request.clone(),
                    resolved: provenance.version.clone(),
                    checksum: None,
                });
            }
            installed.push(provenance);
        }

        let dropped: Vec<LockedPlugin> = locked
            .iter()
            .filter(|entry| !declared.iter().any(|(plugin, _)| *plugin == entry.name))
            .cloned()
            .collect();
        // Written whatever happened to each plugin, so those that succeeded
        // are recorded, and only when something changed, so a level with
        // nothing to record gets no lockfile.
        if rebuilt != locked {
            rebuilt.write(&lockfile_path, &LockfileWrite(()))?;
        }
        for entry in &dropped {
            stderr.warnln(format!(
                "removed `{}` from `{LOCKFILE}` because `{MANIFEST_FILE}` doesn't declare it. To \
                 keep it, run `rover plugin install {}@{}`.",
                entry.name, entry.name, entry.requested
            ));
        }

        if batch {
            match BatchInstallFailure::new(installed.clone(), failed) {
                Some(failure) => return Err(RoverError::new(failure.with_dropped(dropped))),
                None => stderr.print(&StyledText::plain(
                    Tally::of(&installed, Vec::new()).to_string(),
                )),
            }
        } else if let Some((_, failure)) = failed.into_iter().next() {
            return Err(failure);
        }

        Ok(RoverOutput::CliOutput(Box::new(PluginResolveOutput {
            plugins: installed,
            dropped,
        })))
    }

    /// The manifest `--manifest-path` names, made absolute against the
    /// working directory, or `None` without the flag.
    pub(crate) fn named_manifest(&self) -> Option<RoverResult<Utf8PathBuf>> {
        self.manifest_path.as_deref().map(absolute_manifest)
    }
}

/// What a resolve says after locking `installed` for `plugin`, when the
/// lockfile recorded `was` before, if anything.
fn locked_message(
    plugin: PluginName,
    installed: &PluginProvenance,
    was: Option<&semver::Version>,
) -> String {
    match was {
        Some(was) => format!("Locked `{plugin}` at v{} (was v{was}).", installed.version),
        None => format!("Locked `{plugin}` at v{}.", installed.version),
    }
}

/// Why a resolve can't run with downloads disabled: resolving is asking the
/// registry.
fn downloads_disabled() -> RoverError {
    RoverError::new(anyhow!(
        "`rover plugin resolve` needs the plugin registry, but `{NO_DOWNLOAD_ENV}` disables \
         downloads. Unset it and re-run."
    ))
    .with_skip_printing_cause()
}

/// Why a resolve has no lockfile to rebuild: Rover was run through the npm
/// package, which sends global plugins into its own `node_modules`, and no
/// lockfile records those. The package sets `APOLLO_NODE_MODULES_BIN_DIR` on
/// every run, so the way on is a project, not unsetting it.
fn no_level() -> RoverError {
    let mut err = RoverError::new(anyhow!(
        "`rover plugin resolve` has no lockfile to rebuild: outside a project, plugins installed \
         through the npm package go into `node_modules`, which no lockfile records."
    ))
    .with_skip_printing_cause();
    err.set_suggestion(RoverErrorSuggestion::Adhoc(
        "Run it in a project, or create one with `rover plugin install <NAME>@<VERSION> \
         --manifest-path .rover/rover.yaml`."
            .to_string(),
    ));
    err
}

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;
    use rstest::rstest;
    use semver::Version;
    use speculoos::prelude::*;

    use super::*;
    use crate::command::install::{PluginLevel, PluginSource};

    #[rstest]
    #[case::a_new_release(Some(Version::new(2, 1, 0)), "Locked `router` at v2.3.0 (was v2.1.0).")]
    #[case::nothing_locked_before(None, "Locked `router` at v2.3.0.")]
    fn locking_says_what_changed(#[case] was: Option<Version>, #[case] expected: &str) {
        let installed = PluginProvenance::new(
            "router",
            Version::new(2, 3, 0),
            PluginSource::Downloaded,
            PluginLevel::Project,
            Utf8PathBuf::from("/work/.rover/bin/router-v2.3.0"),
        );

        assert_that!(locked_message(PluginName::Router, &installed, was.as_ref()))
            .is_equal_to(expected.to_string());
    }

    #[test]
    fn without_a_level_it_says_to_use_a_project() {
        // Without styling, which depends on the terminal the tests run in.
        assert_that!(console::strip_ansi_codes(&no_level().to_string()).into_owned()).is_equal_to(
            "error: `rover plugin resolve` has no lockfile to rebuild: outside a project, plugins \
             installed through the npm package go into `node_modules`, which no lockfile \
             records.\n        Run it in a project, or create one with `rover plugin install \
             <NAME>@<VERSION> --manifest-path .rover/rover.yaml`.\n"
                .to_string(),
        );
    }

    #[rstest]
    #[case::no_names(&["resolve", "router@2"])]
    #[case::no_download(&["resolve", "--no-download"])]
    #[case::no_save(&["resolve", "--no-save"])]
    fn it_takes_no_plugins_and_no_download_or_save_flags(#[case] args: &[&str]) {
        assert_that!(PluginResolve::try_parse_from(args).map(|_| ())).is_err();
    }
}
