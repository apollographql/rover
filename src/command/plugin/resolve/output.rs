use serde_json::{Value, json};

use crate::{
    command::{CliOutput, install::PluginProvenance, plugin::install::dropped_json},
    plugin::lockfile::LockedPlugin,
};

/// What `rover plugin resolve` installed and removed from the lockfile.
#[derive(Debug)]
pub struct PluginResolveOutput {
    /// Every declared plugin, as an install reports it.
    pub plugins: Vec<PluginProvenance>,
    /// The lockfile entries removed because `rover.yaml` doesn't declare
    /// them.
    pub dropped: Vec<LockedPlugin>,
}

impl CliOutput for PluginResolveOutput {
    /// Nothing on stdout: each plugin reports on stderr as it's resolved.
    fn text(&self) -> String {
        String::new()
    }

    fn json(&self) -> Result<Value, serde_json::Error> {
        Ok(json!({
            "plugins": self.plugins,
            "dropped": dropped_json(&self.dropped),
        }))
    }
}

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;
    use semver::Version;
    use speculoos::prelude::*;

    use super::*;
    use crate::{
        command::{
            RoverOutput,
            install::{PluginLevel, PluginSource},
        },
        plugin::version::{PluginName, VersionRequest},
    };

    fn resolved() -> PluginResolveOutput {
        PluginResolveOutput {
            plugins: vec![PluginProvenance::new(
                "supergraph",
                Version::new(2, 9, 3),
                PluginSource::Downloaded,
                PluginLevel::Project,
                Utf8PathBuf::from("/work/.rover/bin/supergraph-v2.9.3"),
            )],
            dropped: vec![LockedPlugin {
                name: PluginName::Router,
                requested: VersionRequest::Major(2),
                resolved: Version::new(2, 1, 0),
                checksum: None,
            }],
        }
    }

    #[test]
    fn json_reports_each_plugin_and_each_dropped_entry() {
        assert_that!(resolved().json().unwrap()).is_equal_to(json!({
            "plugins": [{
                "name": "supergraph",
                "version": "2.9.3",
                "source": "downloaded",
                "level": "project",
                "path": "/work/.rover/bin/supergraph-v2.9.3",
            }],
            "dropped": [{
                "name": "router",
                "requested": "2",
                "resolved": "2.1.0",
            }],
        }));
    }

    #[test]
    fn text_prints_nothing() {
        let output = RoverOutput::CliOutput(Box::new(resolved()));
        assert_that!(output.get_stdout().unwrap()).is_none();
    }
}
