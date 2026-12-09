//! Declaring what a named install installed in the target level's
//! `rover.yaml`, as `npm install <pkg>` saves to `package.json`.

use camino::{Utf8Path, Utf8PathBuf};

use super::super::ManifestWrite;
use crate::{
    RoverError, RoverErrorSuggestion, RoverResult,
    plugin::{
        error::PluginFailure,
        manifest::{MANIFEST_FILE, ManifestEditor},
        version::{PluginName, VersionRequest},
    },
};

/// The manifest a named install declares its plugins in.
pub(super) struct Declaring {
    manifest: Utf8PathBuf,
    project: bool,
}

impl Declaring {
    /// The manifest of the project whose manifest is `project_manifest`, or
    /// of the global level in `level` when there is none.
    pub(super) fn at(level: &Utf8Path, project_manifest: Option<&Utf8Path>) -> Self {
        Self {
            manifest: project_manifest
                .map_or_else(|| level.join(MANIFEST_FILE), Utf8Path::to_path_buf),
            project: project_manifest.is_some(),
        }
    }

    /// Check that every one of `plugins` can be declared, before anything
    /// is downloaded, so that a manifest Rover can't edit stops the install
    /// rather than leave plugins installed and undeclared.
    pub(super) fn check<'a>(
        &self,
        plugins: impl IntoIterator<Item = (PluginName, &'a VersionRequest)>,
    ) -> RoverResult<()> {
        let mut editor = self.open()?;
        for (plugin, request) in plugins {
            editor
                .set(plugin, request)
                .map_err(|failure| Self::refused(*failure))?;
        }
        editor.render().map_err(|failure| Self::refused(*failure))?;
        Ok(())
    }

    /// Declare `plugin` at `request`, returning what to tell the user, or
    /// `None` when it was already declared that way and nothing changed.
    ///
    /// The manifest is read again rather than kept from [`Self::check`], so a
    /// change made to it while plugins downloaded isn't lost.
    pub(super) fn declare(
        &self,
        plugin: PluginName,
        request: &VersionRequest,
    ) -> RoverResult<Option<String>> {
        let mut editor = self.open()?;
        if !editor
            .set(plugin, request)
            .map_err(|failure| Self::refused(*failure))?
        {
            return Ok(None);
        }
        editor
            .write(&ManifestWrite(()))
            .map_err(|failure| Self::refused(*failure))?;
        let manifest = if self.project {
            format!("this project's `{MANIFEST_FILE}`")
        } else {
            format!("the global `{MANIFEST_FILE}`")
        };
        Ok(Some(format!(
            "Declared `{plugin}` as `{request}` in {manifest}."
        )))
    }

    fn open(&self) -> RoverResult<ManifestEditor> {
        ManifestEditor::open(&self.manifest).map_err(|failure| Self::refused(*failure))
    }

    /// `failure` as an install reports it: with how to install without
    /// declaring anything, too.
    fn refused(failure: PluginFailure) -> RoverError {
        RoverError::new(failure).with_suggestion(RoverErrorSuggestion::Adhoc(
            "To install without declaring the plugin, re-run with `--no-save`.".to_string(),
        ))
    }
}
