//! A named `rover plugin install` declaring what it installed in the target
//! level's `rover.yaml`, through the real binary: in the current spelling of
//! the request, in place of an existing entry or after the others, leaving
//! the rest of the file as it was written, and saying so only when the file
//! changes. A manifest Rover can't edit stops the install before anything is
//! downloaded. A bare install and the deprecated alias declare nothing.

use std::{fs, process::Command};

use assert_cmd::cargo::cargo_bin;
use httpmock::{Method, MockServer};
use indoc::indoc;
use rstest::rstest;
use speculoos::prelude::*;

use super::{install::redact_target, spellings::plugin_tarball};
use crate::support::plugin_levels::{Level, TwoLevels, two_levels};

/// A manifest written by hand, with comments and settings to keep.
const COMMENTED: &str = indoc! {r#"
    # This project's Rover setup.
    settings:
      APOLLO_TELEMETRY_DISABLED: true   # for CI too

    # Pinned plugins.
    plugins:
      # The router we test against.
      router: "2"
"#};

/// What a run printed and did.
struct Run {
    code: Option<i32>,
    /// With the project root, registry address, and target triple redacted.
    stderr: String,
    /// How many plugin artifacts were downloaded.
    downloads: usize,
}

/// Run `rover <args>` in the project at `levels`, against a registry that
/// resolves `latest-2` to v2.9.3 and serves every plugin's artifact.
fn rover(levels: &TwoLevels, args: &[&str]) -> Run {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(Method::HEAD).path_includes("/latest-2");
        then.status(302).header("X-Version", "v2.9.3");
    });
    let artifacts = ["supergraph", "router"].map(|plugin| {
        server.mock(|when, then| {
            when.method(Method::GET)
                .path_includes(format!("/tar/{plugin}/"));
            then.status(200)
                .body(plugin_tarball(plugin, b"#!/bin/sh\nexit 0\n"));
        })
    });
    let host = format!("http://{}", server.address());
    let mut command = Command::new(cargo_bin("rover"));
    levels.apply(&mut command);
    let output = command
        .args(args)
        .args(["--download-host", &host, "--client-timeout", "1"])
        .args(["--skip-update-check", "--telemetry-disabled"])
        .args(["--elv2-license", "accept"])
        .env("NO_COLOR", "1")
        // CI sets these, and an error would print its backtrace.
        .env("RUST_BACKTRACE", "0")
        .env("RUST_LIB_BACKTRACE", "0")
        // binstall reads this directly, and it would move the global root.
        .env_remove("APOLLO_NODE_MODULES_BIN_DIR")
        .env_remove("APOLLO_ROVER_GLOBAL")
        .env_remove("APOLLO_ROVER_NO_DOWNLOAD")
        .output()
        .unwrap();
    let stderr = redact_target(
        &String::from_utf8_lossy(&output.stderr)
            .replace(&host, "[registry]")
            .replace(levels.project.root().as_str(), "[project]")
            .replace('\\', "/")
            .replace(std::env::consts::EXE_SUFFIX, ""),
    );
    Run {
        code: output.status.code(),
        stderr,
        downloads: artifacts.iter().map(|mock| mock.calls()).sum(),
    }
}

fn manifest(levels: &TwoLevels) -> Option<String> {
    fs::read_to_string(levels.project.rover_dir().join("rover.yaml")).ok()
}

fn write_manifest(levels: &TwoLevels, contents: &str) {
    fs::write(levels.project.rover_dir().join("rover.yaml"), contents).unwrap();
}

#[rstest]
fn each_plugin_is_declared_in_its_current_spelling_and_the_rest_is_kept(two_levels: TwoLevels) {
    write_manifest(&two_levels, COMMENTED);

    let run = rover(
        &two_levels,
        &["plugin", "install", "router@=2.1.0", "supergraph@latest-2"],
    );

    assert_that!((run.code, run.downloads))
        .named(&run.stderr)
        .is_equal_to((Some(0), 2));
    assert_that!(manifest(&two_levels)).is_equal_to(Some(format!(
        "{}  supergraph: \"2\"\n",
        COMMENTED.replace("router: \"2\"", "router: \"=2.1.0\"")
    )));
    assert_that!(run.stderr).is_equal_to(
        indoc! {"
            warning: `latest-2` is a deprecated version format. Use `2` instead.
            downloading the 'router' plugin from [registry]/tar/router/[target]/v2.1.0
            the 'router' plugin was successfully installed to [project]/.rover/bin/router-v2.1.0
            Declared `router` as `=2.1.0` in this project's `rover.yaml`.
            downloading the 'supergraph' plugin from [registry]/tar/supergraph/[target]/latest-2
            the 'supergraph' plugin was successfully installed to [project]/.rover/bin/supergraph-v2.9.3
            Declared `supergraph` as `2` in this project's `rover.yaml`.
            2 plugins: 2 installed.
        "}
        .to_string(),
    );
}

#[rstest]
fn naming_a_release_already_installed_still_declares_it(two_levels: TwoLevels) {
    two_levels.seed_plugin(Level::Project, "supergraph", "2.9.3");

    let run = rover(&two_levels, &["plugin", "install", "supergraph@=2.9.3"]);

    assert_that!((run.code, run.downloads))
        .named(&run.stderr)
        .is_equal_to((Some(0), 0));
    assert_that!(manifest(&two_levels))
        .is_equal_to(Some("plugins:\n  supergraph: \"=2.9.3\"\n".to_string()));
    assert_that!(run.stderr).is_equal_to(
        indoc! {"
            `supergraph` v2.9.3 is already installed in this project.
            Declared `supergraph` as `=2.9.3` in this project's `rover.yaml`.
        "}
        .to_string(),
    );
}

#[rstest]
fn a_declaration_that_already_matches_is_left_as_written(two_levels: TwoLevels) {
    let contents = "plugins:\n  router: '=2.1.0'  # pinned\n";
    write_manifest(&two_levels, contents);

    let run = rover(&two_levels, &["plugin", "install", "router@=2.1.0"]);

    assert_that!(run.code)
        .named(&run.stderr)
        .is_equal_to(Some(0));
    assert_that!(manifest(&two_levels)).is_equal_to(Some(contents.to_string()));
    assert_that!(run.stderr).is_equal_to(
        indoc! {"
            downloading the 'router' plugin from [registry]/tar/router/[target]/v2.1.0
            the 'router' plugin was successfully installed to [project]/.rover/bin/router-v2.1.0
        "}
        .to_string(),
    );
}

#[rstest]
fn a_manifest_rover_cannot_edit_stops_the_install_before_any_download(two_levels: TwoLevels) {
    let contents = "plugins: {router: \"2\"}\n";
    write_manifest(&two_levels, contents);

    let run = rover(&two_levels, &["plugin", "install", "supergraph@=2.9.3"]);

    assert_that!((run.code, run.downloads)).is_equal_to((Some(1), 0));
    assert_that!(manifest(&two_levels)).is_equal_to(Some(contents.to_string()));
    assert_that!(two_levels.project.bin_dir().exists()).is_false();
    assert_that!(run.stderr).is_equal_to(
        indoc! {"
            error[E052]: Rover can't update the plugins declared in `[project]/.rover/rover.yaml`.

            Caused by:
                `plugins` is written as a flow mapping (`{ ... }`)
                    Write `plugins:` in `[project]/.rover/rover.yaml` as a block mapping of plugin names to versions, or make the change by hand, then re-run the command.
                    To install without declaring the plugin, re-run with `--no-save`.
        "}
        .to_string(),
    );
}

#[rstest]
fn with_no_save_it_installs_without_declaring(two_levels: TwoLevels) {
    let contents = "plugins: {router: \"2\"}\n";
    write_manifest(&two_levels, contents);

    let run = rover(
        &two_levels,
        &["plugin", "install", "supergraph@=2.9.3", "--no-save"],
    );

    assert_that!((run.code, run.downloads))
        .named(&run.stderr)
        .is_equal_to((Some(0), 1));
    assert_that!(manifest(&two_levels)).is_equal_to(Some(contents.to_string()));
}

#[rstest]
fn a_bare_install_declares_nothing(two_levels: TwoLevels) {
    fs::write(
        two_levels.project.rover_dir().join("plugin-versions.lock"),
        "version = 1\n\n[[plugins]]\nname = \"router\"\nrequested = \"=2.1.0\"\nresolved = \
         \"2.1.0\"\n",
    )
    .unwrap();

    let run = rover(&two_levels, &["plugin", "install"]);

    assert_that!((run.code, run.downloads))
        .named(&run.stderr)
        .is_equal_to((Some(0), 1));
    assert_that!(manifest(&two_levels)).is_none();
}

#[rstest]
fn the_deprecated_alias_records_only_to_the_lockfile(two_levels: TwoLevels) {
    write_manifest(&two_levels, COMMENTED);

    let run = rover(&two_levels, &["install", "--plugin", "router@=2.1.0"]);

    assert_that!(run.code)
        .named(&run.stderr)
        .is_equal_to(Some(0));
    assert_that!(manifest(&two_levels)).is_equal_to(Some(COMMENTED.to_string()));
    assert_that!(
        fs::read_to_string(two_levels.project.rover_dir().join("plugin-versions.lock")).ok()
    )
    .is_equal_to(Some(
        "# This file is generated by Rover. It is not intended for manual editing.\nversion = \
         1\n\n[[plugins]]\nname = \"router\"\nrequested = \"=2.1.0\"\nresolved = \"2.1.0\"\n"
            .to_string(),
    ));
}
