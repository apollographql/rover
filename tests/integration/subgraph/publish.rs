use std::fs;

use assert_cmd::Command;
use httpmock::{Method::POST, MockServer};
use insta::assert_json_snapshot;
use serde_json::Value;
use serial_test::serial;

const PUBLISH_WITH_LAUNCH_RESPONSE: &str = r#"{"data":{"graph":{"publishSubgraph":{
    "compositionConfig":{"schemaHash":"123456"},
    "errors":[],
    "didUpdateGateway":true,
    "serviceWasCreated":false,
    "serviceWasUpdated":true,
    "launch":{"id":"launch-1"},
    "launchUrl":"https://studio.apollographql.com/graph/my-graph/launches/launch-1",
    "launchCliCopy":null
}}}}"#;

const LAUNCH_STATUS_RESPONSE: &str = r#"{"data":{"graph":{"variant":{"launch":{
    "id":"launch-1",
    "graphId":"my-graph",
    "graphVariant":"current",
    "status":"LAUNCH_COMPLETED",
    "downstreamLaunches":[{
        "id":"launch-2",
        "graphId":"my-graph",
        "graphVariant":"mobile",
        "status":"LAUNCH_COMPLETED"
    }]
}}}}}"#;

const LAUNCH_STATUS_WITH_FAILED_DOWNSTREAM_LAUNCH_RESPONSE: &str = r#"{"data":{"graph":{"variant":{"launch":{
    "id":"launch-1",
    "graphId":"my-graph",
    "graphVariant":"current",
    "status":"LAUNCH_COMPLETED",
    "downstreamLaunches":[{
        "id":"launch-2",
        "graphId":"my-graph",
        "graphVariant":"mobile",
        "status":"LAUNCH_FAILED"
    }]
}}}}}"#;

const PUBLISH_WITH_LAUNCH_AND_CLI_COPY_RESPONSE: &str = r#"{"data":{"graph":{"publishSubgraph":{
    "compositionConfig":{"schemaHash":"123456"},
    "errors":[],
    "didUpdateGateway":true,
    "serviceWasCreated":false,
    "serviceWasUpdated":true,
    "launch":{"id":"launch-1"},
    "launchUrl":"https://studio.apollographql.com/graph/my-graph/launches/launch-1",
    "launchCliCopy":"You can monitor this launch in Apollo Studio: https://studio.apollographql.com/graph/my-graph/launches/launch-1"
}}}}"#;

const LAUNCH_STATUS_NO_DOWNSTREAM_RESPONSE: &str = r#"{"data":{"graph":{"variant":{"launch":{
    "id":"launch-1",
    "graphId":"my-graph",
    "graphVariant":"current",
    "status":"LAUNCH_COMPLETED",
    "downstreamLaunches":[]
}}}}}"#;

const LAUNCH_STATUS_STILL_RUNNING_RESPONSE: &str = r#"{"data":{"graph":{"variant":{"launch":{
    "id":"launch-1",
    "graphId":"my-graph",
    "graphVariant":"current",
    "status":"LAUNCH_INITIATED",
    "supersededAt":null,
    "downstreamLaunches":[]
}}}}}"#;

/// Runs `rover subgraph publish` against a mock Studio server stubbing the
/// publish mutation (returning `publish_response`) and the launch status
/// poll query (returning `launch_status_response`), with the given extra
/// CLI args, and returns the process output. `--no-url` skips routing-url
/// determination entirely, so no routing-url-fetch mock is needed.
fn run_subgraph_publish(
    publish_response: &str,
    launch_status_response: &str,
    extra_args: &[&str],
) -> std::process::Output {
    let server = MockServer::start();

    let mutation_mock = server.mock(|when, then| {
        when.method(POST).body_includes("SubgraphPublishMutation");
        then.status(200)
            .header("content-type", "application/json")
            .body(publish_response);
    });
    let launch_status_mock = server.mock(|when, then| {
        when.method(POST)
            .body_includes("SubgraphPublishLaunchStatusQuery");
        then.status(200)
            .header("content-type", "application/json")
            .body(launch_status_response);
    });

    let temp = tempfile::tempdir().unwrap();
    let schema = temp.path().join("schema.graphql");
    fs::write(&schema, "type Query { hello: String }").unwrap();

    let output = Command::cargo_bin("rover")
        .unwrap()
        .env("APOLLO_KEY", "testkey")
        .env("APOLLO_REGISTRY_URL", server.base_url())
        .arg("subgraph")
        .arg("publish")
        .arg("my-graph@current")
        .arg("--name")
        .arg("my-subgraph")
        .arg("--schema")
        .arg(&schema)
        .arg("--no-url")
        .args(extra_args)
        .output()
        .unwrap();

    mutation_mock.assert();
    launch_status_mock.assert();
    output
}

/// Verifies that `rover subgraph publish`'s text output (stderr) reports a
/// contract-variant downstream launch triggered by the publish, exercising
/// the real CLI, the extended publish mutation, and the launch status poll
/// query -- the same end-to-end path `graph_publish_reports_triggered_downstream_launches_in_text`
/// covers for `graph publish`.
#[test]
#[serial]
fn subgraph_publish_reports_triggered_downstream_launches_in_text() {
    let output = run_subgraph_publish(PUBLISH_WITH_LAUNCH_RESPONSE, LAUNCH_STATUS_RESPONSE, &[]);

    assert!(
        output.status.success(),
        "expected a zero exit code; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Triggered downstream launches for 1 contract variant: mobile."),
        "stderr did not contain the expected launch line: {stderr}"
    );
    assert!(
        stderr.contains(
            "View launch details at: https://studio.apollographql.com/graph/my-graph/launches/launch-1"
        ),
        "stderr did not contain the expected launch link: {stderr}"
    );
}

/// Same scenario as above, but verifying the JSON output shape. `--format
/// json` still prints the same stderr report (`Publish::run` always writes
/// to stderr regardless of format) -- this needs its own run because the
/// *assertions* differ, not because rendering is skipped: stdout carries
/// the JSON envelope here instead of the schema-hash-only success message.
#[test]
#[serial]
fn subgraph_publish_reports_triggered_downstream_launches_in_json() {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_RESPONSE,
        LAUNCH_STATUS_RESPONSE,
        &["--format", "json"],
    );

    assert!(
        output.status.success(),
        "expected a zero exit code; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_snapshot!(json);
}

/// Verifies that `rover subgraph publish --include-contract-checks` exits non-zero and reports
/// which contract variant's downstream launch failed, even though the schema
/// publish itself succeeded -- the outcome is carried as data on
/// `SubgraphPublishResponse`, not as an `Err` from `publish::run`, and
/// `PublishLaunchesOutput` (used inline by `Publish::run`) is what turns a
/// `FAILED` status into the command's actual non-zero exit.
#[test]
#[serial]
fn subgraph_publish_fails_when_a_downstream_launch_fails() {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_RESPONSE,
        LAUNCH_STATUS_WITH_FAILED_DOWNSTREAM_LAUNCH_RESPONSE,
        &["--include-contract-checks"],
    );

    assert!(
        !output.status.success(),
        "expected a nonzero exit code; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("downstream contract launch failed: mobile"),
        "stderr did not contain the expected failure detail: {stderr}"
    );
}

/// Same failure scenario as above, but verifying `--format json` still
/// carries the full publish response as `data` (rather than `null`) and a
/// matching `error.code`, via `RoverClientError::PublishLaunchFailure`.
#[test]
#[serial]
fn subgraph_publish_json_includes_data_and_error_code_when_a_downstream_launch_fails() {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_RESPONSE,
        LAUNCH_STATUS_WITH_FAILED_DOWNSTREAM_LAUNCH_RESPONSE,
        &["--format", "json", "--include-contract-checks"],
    );

    assert!(
        !output.status.success(),
        "expected a nonzero exit code; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_snapshot!(json);
}

/// `RoverOutput::SubgraphPublishResponse`'s text rendering suppresses
/// `launch_cli_copy` when a launch report was already printed, since both
/// mention the same launch URL. Verifies the URL appears exactly once in
/// stderr when downstream launches were triggered, rather than once from
/// the report and once from `launch_cli_copy`.
#[test]
#[serial]
fn subgraph_publish_suppresses_launch_cli_copy_when_a_report_was_printed() {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_AND_CLI_COPY_RESPONSE,
        LAUNCH_STATUS_RESPONSE,
        &[],
    );

    assert!(
        output.status.success(),
        "expected a zero exit code; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    let url = "https://studio.apollographql.com/graph/my-graph/launches/launch-1";
    assert_eq!(
        stderr.matches(url).count(),
        1,
        "expected the launch URL to appear exactly once in stderr, got: {stderr}"
    );
}

/// Same suppression logic as above, but for the case it must *not* trigger:
/// when the publish triggered no downstream launches, no report is printed,
/// so `launch_cli_copy` should still print normally.
#[test]
#[serial]
fn subgraph_publish_prints_launch_cli_copy_when_no_downstream_launches_were_triggered() {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_AND_CLI_COPY_RESPONSE,
        LAUNCH_STATUS_NO_DOWNSTREAM_RESPONSE,
        &[],
    );

    assert!(
        output.status.success(),
        "expected a zero exit code; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "You can monitor this launch in Apollo Studio: https://studio.apollographql.com/graph/my-graph/launches/launch-1"
        ),
        "stderr did not contain launch_cli_copy: {stderr}"
    );
    assert!(
        !stderr.contains("Triggered downstream launches"),
        "no report should have been printed: {stderr}"
    );
}

/// `--check` gates the publish on the check's result, so there is nothing for `--background`
/// (start the check and don't wait for it) to mean here; it belongs to `subgraph check`. 0.x
/// accepted it here anyway, so it's still accepted, with a warning that it has moved, and the
/// publish goes ahead as usual.
#[test]
#[serial]
fn background_is_accepted_with_a_deprecation_warning() {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_RESPONSE,
        LAUNCH_STATUS_RESPONSE,
        &["--background"],
    );

    assert!(
        output.status.success(),
        "expected a zero exit code; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Warning: `--background` has moved to `rover subgraph check --background`, and will be removed from `rover subgraph publish` in a future version. It has no effect here: `publish --check` always waits for the check, because the check decides whether the publish happens."
        ),
        "stderr did not contain the deprecation warning: {stderr}"
    );
}

/// Deprecated, so it isn't offered in `--help`.
#[test]
fn background_is_not_listed_in_publish_help() {
    let output = Command::cargo_bin("rover")
        .unwrap()
        .args(["subgraph", "publish", "--help"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("--background"));
}

/// Without `--include-contract-checks`, a failed downstream contract-variant launch is a warning,
/// not a failure: the schema was published, and 0.x didn't fail on a contract variant's launch.
#[test]
#[serial]
fn subgraph_publish_warns_when_a_downstream_launch_fails_without_include_contract_checks() {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_RESPONSE,
        LAUNCH_STATUS_WITH_FAILED_DOWNSTREAM_LAUNCH_RESPONSE,
        &[],
    );

    assert!(
        output.status.success(),
        "expected a zero exit code; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Warning: The publish succeeded, but a downstream contract launch failed: mobile. Pass --include-contract-checks to make this fail the command."
        ),
        "stderr did not contain the expected warning: {stderr}"
    );
}

/// Same scenario as above with `--format json`: no `error`, and the failed launch is still in
/// `data.downstream_launches`.
#[test]
#[serial]
fn subgraph_publish_json_reports_a_failed_downstream_launch_without_an_error_without_include_contract_checks()
 {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_RESPONSE,
        LAUNCH_STATUS_WITH_FAILED_DOWNSTREAM_LAUNCH_RESPONSE,
        &["--format", "json"],
    );

    assert!(
        output.status.success(),
        "expected a zero exit code; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_snapshot!(json);
}

/// When Rover stops waiting for the launch (E065), the schema was still published, so
/// `--format json` keeps the publish response in `data`, as it does for a failed launch (E047),
/// with `launch_status: null` since Rover never learned the outcome.
#[test]
#[serial]
fn subgraph_publish_json_keeps_the_publish_response_when_the_launch_wait_times_out() {
    let output = run_subgraph_publish(
        PUBLISH_WITH_LAUNCH_RESPONSE,
        LAUNCH_STATUS_STILL_RUNNING_RESPONSE,
        &["--format", "json", "--checks-timeout", "0"],
    );

    assert_eq!(
        output.status.code(),
        Some(1),
        "expected exit code 1; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_snapshot!(json);
}

/// A failed `--check` stops the publish with the check commands' E043, and `--format json`
/// reports the check result as `data` (`json_version` "3", the check's shape), rather than an
/// uncoded error with `data: null`.
#[test]
#[serial]
fn subgraph_publish_check_failure_is_e043_with_the_check_result() {
    let server = MockServer::start();
    // Not asserted: whether the check asks is an implementation detail.
    server.mock(|when, then| {
        when.method(POST).body_includes("IsFederatedGraph");
        then.status(200)
            .header("content-type", "application/json")
            .body(r#"{"data":{"graph":{"variant":{"subgraphs":[{"name":"my-subgraph"}]}}}}"#);
    });
    let submission_mock = server.mock(|when, then| {
        when.method(POST).body_includes("SubgraphCheckMutation");
        then.status(200)
            .header("content-type", "application/json")
            .body(
                r#"{"data":{"graph":{"variant":{"submitSubgraphCheckAsync":{
                    "__typename":"CheckRequestSuccess",
                    "targetURL":"https://studio.apollographql.com/graph/my-graph/checks/1",
                    "workflowID":"workflow-1"
                }}}}}"#,
            );
    });
    let status_mock = server.mock(|when, then| {
        when.method(POST)
            .body_includes("SubgraphCheckWorkflowStatusQuery");
        then.status(200)
            .header("content-type", "application/json")
            .body(r#"{"data":{"graph":{"checkWorkflow":{"status":"FAILED","tasks":[]}}}}"#);
    });
    let fetch_mock = server.mock(|when, then| {
        when.method(POST)
            .body_includes("SubgraphCheckWorkflowQuery");
        then.status(200)
            .header("content-type", "application/json")
            .body(
                r#"{"data":{"graph":{"checkWorkflow":{
            "status":"FAILED",
            "tasks":[{
                "__typename":"DownstreamCheckTask",
                "status":"FAILED",
                "targetURL":"https://studio.apollographql.com/graph/my-graph/checks/downstream",
                "results":[{
                    "__typename":"DownstreamCheckResult",
                    "blocking":true,
                    "downstreamGraphID":"my-graph",
                    "downstreamVariantName":"mobile",
                    "downstreamWorkflow":{"status":"FAILED"},
                    "failsUpstreamWorkflow":true
                }]
            }]
        }}}}"#,
            );
    });
    let publish_mock = server.mock(|when, then| {
        when.method(POST).body_includes("SubgraphPublishMutation");
        then.status(500);
    });

    let temp = tempfile::tempdir().unwrap();
    let schema = temp.path().join("schema.graphql");
    fs::write(&schema, "type Query { hello: String }").unwrap();

    let output = Command::cargo_bin("rover")
        .unwrap()
        .env("APOLLO_KEY", "testkey")
        .env("APOLLO_REGISTRY_URL", server.base_url())
        .args(["subgraph", "publish", "my-graph@current", "--check"])
        .arg("--schema")
        .arg(&schema)
        .args(["--name", "my-subgraph", "--no-url"])
        .args(["--format", "json"])
        .output()
        .unwrap();

    submission_mock.assert();
    status_mock.assert();
    fetch_mock.assert();
    publish_mock.assert_calls(0);

    assert!(
        !output.status.success(),
        "expected a nonzero exit code; stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_json_snapshot!(json);
}

const ASYNC_PUBLISH_RESPONSE: &str = r#"{"data":{"graph":{"publishSubgraphsAsyncBuild":{
    "launch":{"id":"launch-1"},
    "launchUrl":"https://studio.apollographql.com/graph/my-graph/launches/launch-1",
    "launchCliCopy":null,
    "isNewLaunch":true
}}}}"#;

const ASYNC_PUBLISH_REUSED_LAUNCH_RESPONSE: &str = r#"{"data":{"graph":{"publishSubgraphsAsyncBuild":{
    "launch":{"id":"launch-1"},
    "launchUrl":null,
    "launchCliCopy":null,
    "isNewLaunch":false
}}}}"#;

const LAUNCH_RESULT_SUCCESS_RESPONSE: &str = r#"{"data":{"graph":{"variant":{"launch":{
    "isPublished":true,
    "subgraphChanges":[{"name":"my-subgraph","type":"MODIFICATION"}],
    "build":{"result":{"__typename":"BuildSuccess","coreSchema":{"apiHash":"123456"}}}
}}}}}"#;

const LAUNCH_RESULT_COMPOSITION_FAILURE_RESPONSE: &str = r#"{"data":{"graph":{"variant":{"launch":{
    "isPublished":false,
    "subgraphChanges":[{"name":"my-subgraph","type":"MODIFICATION"}],
    "build":{"result":{"__typename":"BuildFailure","errorMessages":[
        {"code":"INVALID_GRAPHQL","message":"Unknown type \"Foo\"."}
    ]}}
}}}}}"#;

/// Runs `rover subgraph publish --async` against a mock Studio server stubbing the
/// async publish mutation, the launch status poll query and the launch result query, and
/// asserts that the sync mutation is never sent.
fn run_async_subgraph_publish(
    publish_response: &str,
    launch_result_response: &str,
    extra_args: &[&str],
) -> std::process::Output {
    let server = MockServer::start();

    let async_mutation_mock = server.mock(|when, then| {
        when.method(POST)
            .body_includes("SubgraphPublishAsyncMutation");
        then.status(200)
            .header("content-type", "application/json")
            .body(publish_response);
    });
    let sync_mutation_mock = server.mock(|when, then| {
        when.method(POST).body_includes("SubgraphPublishMutation");
        then.status(500);
    });
    let launch_status_mock = server.mock(|when, then| {
        when.method(POST)
            .body_includes("SubgraphPublishLaunchStatusQuery");
        then.status(200)
            .header("content-type", "application/json")
            .body(LAUNCH_STATUS_NO_DOWNSTREAM_RESPONSE);
    });
    let launch_result_mock = server.mock(|when, then| {
        when.method(POST)
            .body_includes("SubgraphPublishLaunchResultQuery");
        then.status(200)
            .header("content-type", "application/json")
            .body(launch_result_response);
    });

    let temp = tempfile::tempdir().unwrap();
    let schema = temp.path().join("schema.graphql");
    fs::write(&schema, "type Query { hello: String }").unwrap();

    let output = Command::cargo_bin("rover")
        .unwrap()
        .env("APOLLO_KEY", "testkey")
        .env("APOLLO_REGISTRY_URL", server.base_url())
        .args([
            "subgraph",
            "publish",
            "my-graph@current",
            "--name",
            "my-subgraph",
        ])
        .arg("--schema")
        .arg(&schema)
        .arg("--no-url")
        .arg("--async")
        .args(extra_args)
        .output()
        .unwrap();

    async_mutation_mock.assert();
    sync_mutation_mock.assert_calls(0);
    launch_status_mock.assert();
    launch_result_mock.assert();
    output
}

#[test]
#[serial]
fn subgraph_publish_async_reports_the_launch_result_in_json() {
    let output = run_async_subgraph_publish(
        ASYNC_PUBLISH_RESPONSE,
        LAUNCH_RESULT_SUCCESS_RESPONSE,
        &["--format", "json"],
    );

    assert!(
        output.status.success(),
        "expected a zero exit code; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["api_schema_hash"], "123456");
    assert_eq!(json["data"]["supergraph_was_updated"], true);
    assert_eq!(json["data"]["subgraph_was_created"], false);
    assert_eq!(json["data"]["subgraph_was_updated"], true);
    assert_eq!(json["data"]["launch_status"], "COMPLETED");
    assert_eq!(json["error"], Value::Null);
}

#[test]
#[serial]
fn subgraph_publish_async_reports_composition_errors_like_sync_publish() {
    let output = run_async_subgraph_publish(
        ASYNC_PUBLISH_RESPONSE,
        LAUNCH_RESULT_COMPOSITION_FAILURE_RESPONSE,
        &["--format", "json"],
    );

    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["supergraph_was_updated"], false);
    assert_eq!(json["data"]["api_schema_hash"], Value::Null);
    assert!(
        json.to_string().contains("Unknown type"),
        "expected the composition error in the output: {json}"
    );
}

#[test]
#[serial]
fn subgraph_publish_async_reports_a_reused_launch_as_not_updated() {
    let output = run_async_subgraph_publish(
        ASYNC_PUBLISH_REUSED_LAUNCH_RESPONSE,
        LAUNCH_RESULT_SUCCESS_RESPONSE,
        &[],
    );

    assert!(
        output.status.success(),
        "expected a zero exit code; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        text.contains("'my-subgraph' subgraph was NOT updated because no changes were detected"),
        "expected the unchanged-subgraph message: {text}"
    );
}
