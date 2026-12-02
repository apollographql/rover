//! `rover plugin install --no-save` through the real binary: the plugin is
//! installed where any install would put it, and neither the level's
//! `rover.yaml` nor its `plugin-versions.lock` is touched. With nothing named,
//! or a `--manifest-path` that doesn't exist yet, there is nothing to install
//! without recording it, and the install is refused.

use std::{fs, process::Command};

use assert_cmd::cargo::cargo_bin;
use indoc::indoc;
use rstest::rstest;
use serde_json::json;
use speculoos::prelude::*;

use super::levels::{HEADER, LOCKED, downloaded, lockfile, rover};
use crate::support::plugin_levels::{Level, TwoLevels, two_levels};

const MANIFEST: &str = indoc! {r#"
    # Pinned plugins.
    plugins:
      router: "=2.1.0"
"#};

/// What `router@=2.1.0` records in a lockfile.
const ROUTER_LOCKED: &str = "version = 1\n\n[[plugins]]\nname = \"router\"\nrequested = \
                             \"=2.1.0\"\nresolved = \"2.1.0\"\n";

fn manifest(dir: &camino::Utf8Path) -> Option<String> {
    fs::read_to_string(dir.join("rover.yaml")).ok()
}

#[rstest]
fn a_project_install_leaves_the_manifest_and_lockfile_as_they_were(two_levels: TwoLevels) {
    let root = two_levels.project.rover_dir();
    fs::write(root.join("rover.yaml"), MANIFEST).unwrap();
    fs::write(root.join("plugin-versions.lock"), ROUTER_LOCKED).unwrap();

    let (code, json) = rover(
        &two_levels,
        &["plugin", "install", "supergraph@=2.9.3", "--no-save"],
        &[],
    );

    assert_that!((code, &json["data"]["plugins"]))
        .named(&json.to_string())
        .is_equal_to((Some(0), &downloaded(&two_levels, Level::Project)));
    assert_that!((manifest(&root), lockfile(&root)))
        .is_equal_to((Some(MANIFEST.to_string()), Some(ROUTER_LOCKED.to_string())));
}

#[rstest]
fn a_global_install_creates_neither_file(two_levels: TwoLevels) {
    fs::remove_dir(two_levels.project.rover_dir()).unwrap();

    let (code, json) = rover(
        &two_levels,
        &["plugin", "install", "supergraph@=2.9.3", "--no-save"],
        &[],
    );

    assert_that!((code, &json["data"]["plugins"]))
        .named(&json.to_string())
        .is_equal_to((Some(0), &downloaded(&two_levels, Level::Global)));
    let global = two_levels.global.rover_dir();
    assert_that!((manifest(&global), lockfile(&global))).is_equal_to((None, None));
}

/// The lockfile isn't read, since nothing is written to it, so one Rover
/// can't use doesn't stop an install that won't record anything.
#[rstest]
fn a_lockfile_rover_cannot_use_does_not_stop_it(two_levels: TwoLevels) {
    let root = two_levels.project.rover_dir();
    let unusable = "version = 2\n";
    fs::write(root.join("plugin-versions.lock"), unusable).unwrap();

    let (code, json) = rover(
        &two_levels,
        &["plugin", "install", "supergraph@=2.9.3", "--no-save"],
        &[],
    );

    assert_that!((code, &json["data"]["plugins"]))
        .named(&json.to_string())
        .is_equal_to((Some(0), &downloaded(&two_levels, Level::Project)));
    assert_that!(lockfile(&root)).is_equal_to(Some(unusable.to_string()));
}

/// The same install without the flag records it, so the flag is what kept
/// the files alone above.
#[rstest]
fn without_it_the_install_is_recorded(two_levels: TwoLevels) {
    let (code, json) = rover(
        &two_levels,
        &["plugin", "install", "supergraph@=2.9.3"],
        &[],
    );

    assert_that!(code)
        .named(&json.to_string())
        .is_equal_to(Some(0));
    assert_that!(lockfile(&two_levels.project.rover_dir()))
        .is_equal_to(Some(format!("{HEADER}{LOCKED}")));
}

#[rstest]
fn with_nothing_named_it_is_refused_before_anything_installs(two_levels: TwoLevels) {
    let root = two_levels.project.rover_dir();
    fs::write(root.join("rover.yaml"), MANIFEST).unwrap();
    let mut command = Command::new(cargo_bin("rover"));
    two_levels.apply(&mut command);
    let output = command
        .args(["plugin", "install", "--no-save"])
        .env("NO_COLOR", "1")
        .output()
        .unwrap();

    // The usage line that follows lists whichever environment variables the
    // fixture set, so only the error itself is pinned.
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_that!((
        output.status.code(),
        stderr.lines().take(2).collect::<Vec<_>>()
    ))
    .is_equal_to((
        Some(2),
        vec![
            "error: the following required arguments were not provided:",
            "  <NAME@VERSION>...",
        ],
    ));
    assert_that!(two_levels.project.bin_dir().exists()).is_false();
}

#[rstest]
fn a_manifest_path_that_does_not_exist_yet_is_refused(two_levels: TwoLevels) {
    let (code, json) = rover(
        &two_levels,
        &[
            "plugin",
            "install",
            "supergraph@=2.9.3",
            "--no-save",
            "--manifest-path",
            "app/.rover/rover.yaml",
        ],
        &[],
    );

    let manifest = two_levels
        .working_dir()
        .join("app")
        .join(".rover")
        .join("rover.yaml");
    assert_that!((code, &json["error"])).is_equal_to((
        Some(1),
        &json!({
            "message": format!("`{manifest}` doesn't exist, and `--no-save` won't create it."),
            "code": null,
        }),
    ));
    assert_that!((
        two_levels.working_dir().join("app").exists(),
        two_levels.global.bin_dir().exists(),
    ))
    .is_equal_to((false, false));
}
