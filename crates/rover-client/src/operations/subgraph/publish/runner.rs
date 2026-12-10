use std::time::Duration;

use apollo_federation_types::rover::{BuildError, BuildErrors};
use graphql_client::*;
use rover_studio::types::GraphRef;
use rover_tower::poll_retry::poll_until_complete;
use tower::{Service, ServiceExt};

use super::{
    service::{SubgraphPublishAsync, SubgraphPublishLaunchResult, SubgraphPublishLaunchStatus},
    types::*,
};
use crate::{
    blocking::StudioClient,
    operations::{
        config::is_federated::{self, IsFederatedInput},
        graph::{variant, variant::VariantListInput},
    },
    shared::{DownstreamLaunch, LaunchStatus},
    RoverClientError,
};

#[derive(GraphQLQuery)]
// The paths are relative to the directory where your `Cargo.toml` is located.
// Both json and the GraphQL schema language are supported as sources for the schema
#[graphql(
    query_path = "src/operations/subgraph/publish/publish_mutation.graphql",
    schema_path = ".schema/schema.graphql",
    response_derives = "Eq, PartialEq, Debug, Serialize, Deserialize",
    deprecated = "warn"
)]
/// This struct is used to generate the module containing `Variables` and
/// `ResponseData` structs.
/// Snake case of this name is the mod name. i.e. subgraph_publish_mutation
pub(crate) struct SubgraphPublishMutation;

/// Publishes a subgraph schema. If the publish triggered a launch and
/// `launch_poll_timeout_seconds` is `Some`, polls until it (and every
/// downstream contract-variant launch it triggered) reaches a terminal
/// state. The outcome -- including a launch or downstream launch that ended
/// `LAUNCH_FAILED` -- is reported as data on the returned response, not as
/// an `Err`: the subgraph publish itself already succeeded by this point,
/// matching `graph publish`'s approach.
///
/// `launch_poll_timeout_seconds: None` skips polling entirely, and requests
/// `ASYNC` downstream-launch initiation instead of `SYNC` -- avoiding the
/// server-side wait too, not just the client-side one.
pub async fn run(
    input: SubgraphPublishInput,
    client: &StudioClient,
    launch_poll_timeout_seconds: Option<u64>,
) -> Result<SubgraphPublishResponse, RoverClientError> {
    let graph_ref = input.graph_ref.clone();
    let mut variables: MutationVariables = input.clone().into();
    // `SYNC` only when we're actually going to poll the result -- otherwise
    // this publish would still pay for synchronous
    // downstream-launch initiation server-side even though nothing reads the
    // result. Explicitly `Some(ASYNC)` rather than `None`: `graphql_client`
    // serializes a `None` variable as JSON `null` (this operation doesn't opt
    // into `skip_serializing_none`), and per the GraphQL spec a variable's
    // schema default only applies when it's *omitted*, not when it's
    // explicitly `null` -- so `None` here wouldn't reliably fall back to the
    // schema's `ASYNC` default the way an absent variable would.
    variables.downstream_launch_initiation = Some(match launch_poll_timeout_seconds {
        Some(_) => subgraph_publish_mutation::DownstreamLaunchInitiation::SYNC,
        None => subgraph_publish_mutation::DownstreamLaunchInitiation::ASYNC,
    });
    ensure_federated_or_converting(&input, client).await?;
    let data = client.post::<SubgraphPublishMutation>(variables).await?;
    let publish_response = get_publish_response_from_data(data, graph_ref.clone())?;

    // A publish with composition errors shouldn't make the caller wait on a
    // launch poll before seeing them -- skip straight to reporting the
    // errors, the same way `graph publish` skips polling on `NO_CHANGES`.
    let has_composition_errors = publish_response.errors.iter().any(Option::is_some);
    let maybe_launch_id = if has_composition_errors {
        None
    } else {
        publish_response
            .launch
            .as_ref()
            .map(|launch| launch.id.clone())
    };

    let LaunchesReport {
        launch_status,
        launch_superseded,
        downstream_launches,
    } = match (maybe_launch_id, launch_poll_timeout_seconds) {
        (Some(launch_id), Some(timeout_seconds)) => {
            match poll_launch(&graph_ref, &launch_id, client, timeout_seconds).await {
                Ok(snapshot) => LaunchesReport::new(snapshot),
                // The publish succeeded; keep its response for the caller to
                // report, as a failed launch does.
                Err(RoverClientError::LaunchTimeoutError { url }) => {
                    let response = build_response(publish_response, None, false, Vec::new());
                    return Err(RoverClientError::PublishLaunchTimeout {
                        url,
                        publish_response: serde_json::json!(response),
                    });
                }
                Err(err) => return Err(err),
            }
        }
        _ => LaunchesReport {
            launch_status: None,
            launch_superseded: false,
            downstream_launches: Vec::new(),
        },
    };

    Ok(build_response(
        publish_response,
        launch_status,
        launch_superseded,
        downstream_launches,
    ))
}

/// Publishes a subgraph schema with `publishSubgraphsAsyncBuild`, which
/// returns as soon as the launch is created instead of holding the request
/// open while the supergraph builds. Polls the launch the same way `run`
/// does, then reads composition errors, subgraph changes and the API schema
/// hash from the finished launch, so the response matches `run`'s.
///
/// Composition errors are reported in `build_errors` with no
/// `launch_status`, as `run` reports them, rather than as a failed launch.
pub async fn run_async(
    input: SubgraphPublishInput,
    client: &StudioClient,
    launch_poll_timeout_seconds: u64,
) -> Result<SubgraphPublishResponse, RoverClientError> {
    let graph_ref = input.graph_ref.clone();
    let subgraph = input.subgraph.clone();
    ensure_federated_or_converting(&input, client).await?;
    let mut publish_service = SubgraphPublishAsync::new(
        client
            .studio_graphql_service()
            .map_err(|err| RoverClientError::ServiceReady(Box::new(err)))?,
    );
    let publish_response = publish_service.ready().await?.call(input).await?;
    let is_new_launch = publish_response.is_new_launch;
    let launch_url = publish_response.launch_url;
    let launch_cli_copy = publish_response.launch_cli_copy;

    let Some(launch) = publish_response.launch else {
        return Ok(build_async_response(
            &subgraph,
            is_new_launch,
            launch_url,
            launch_cli_copy,
            None,
            None,
        ));
    };

    let snapshot =
        match poll_launch(&graph_ref, &launch.id, client, launch_poll_timeout_seconds).await {
            Ok(snapshot) => snapshot,
            Err(RoverClientError::LaunchTimeoutError { url }) => {
                let response = build_async_response(
                    &subgraph,
                    is_new_launch,
                    launch_url,
                    launch_cli_copy,
                    None,
                    None,
                );
                return Err(RoverClientError::PublishLaunchTimeout {
                    url,
                    publish_response: serde_json::json!(response),
                });
            }
            Err(err) => return Err(err),
        };

    let mut result_service = SubgraphPublishLaunchResult::new(
        client
            .studio_graphql_service()
            .map_err(|err| RoverClientError::ServiceReady(Box::new(err)))?,
    );
    let launch_result = result_service
        .ready()
        .await?
        .call(LaunchStatusInput {
            graph_ref,
            launch_id: launch.id,
        })
        .await?;

    Ok(build_async_response(
        &subgraph,
        is_new_launch,
        launch_url,
        launch_cli_copy,
        Some(LaunchesReport::new(snapshot)),
        launch_result,
    ))
}

/// Builds `run_async`'s response from the finished launch. `launches` and
/// `launch_result` are `None` when there was no launch to poll.
///
/// When `is_new_launch` is false, the orchestrator skipped the publish because
/// the variant's build input already matched its latest launch, and the launch
/// is that earlier one. Its build result still applies, but its subgraph
/// changes and publish came from an earlier publish, so nothing is reported
/// as updated, matching `run` for an unchanged subgraph.
fn build_async_response(
    subgraph: &str,
    is_new_launch: bool,
    launch_url: Option<String>,
    launch_cli_copy: Option<String>,
    launches: Option<LaunchesReport>,
    launch_result: Option<LaunchResult>,
) -> SubgraphPublishResponse {
    let (is_published, subgraph_changes, build_result) = match launch_result {
        Some(result) => (
            result.is_published.unwrap_or(false),
            result.subgraph_changes,
            result.build.and_then(|build| build.result),
        ),
        None => (false, Some(Vec::new()), None),
    };

    let (api_schema_hash, build_errors): (Option<String>, BuildErrors) = match build_result {
        Some(LaunchBuildResult::BuildSuccess(success)) => {
            (Some(success.core_schema.api_hash), BuildErrors::new())
        }
        Some(LaunchBuildResult::BuildFailure(failure)) => (
            None,
            failure
                .error_messages
                .into_iter()
                .map(|error| {
                    BuildError::composition_error(error.code, Some(error.message), None, None)
                })
                .collect(),
        ),
        None => (None, BuildErrors::new()),
    };

    // GraphOS computes a launch's subgraph changes against the previous
    // launch, so a variant's first launch has none to compare with and returns
    // `null`. Every subgraph in that launch is new.
    let change_type = match subgraph_changes {
        _ if !is_new_launch => None,
        None => Some(SubgraphChangeType::ADDITION),
        Some(changes) => changes
            .into_iter()
            .find(|change| change.name == subgraph)
            .map(|change| change.type_),
    };
    let subgraph_was_created = matches!(change_type, Some(SubgraphChangeType::ADDITION));
    let subgraph_was_updated =
        subgraph_was_created || matches!(change_type, Some(SubgraphChangeType::MODIFICATION));

    let LaunchesReport {
        launch_status,
        launch_superseded,
        downstream_launches,
    } = match launches {
        // Like `run`, composition errors are reported as build errors, not as
        // a failed launch.
        Some(report) if build_errors.is_empty() => report,
        _ => LaunchesReport {
            launch_status: None,
            launch_superseded: false,
            downstream_launches: Vec::new(),
        },
    };

    SubgraphPublishResponse {
        api_schema_hash,
        supergraph_was_updated: is_new_launch && is_published,
        subgraph_was_created,
        subgraph_was_updated,
        build_errors,
        launch_url,
        launch_cli_copy,
        launch_status,
        launch_superseded,
        downstream_launches,
    }
}

/// We don't want to implicitly convert non-federated graph to supergraphs.
/// Error here if no --convert flag is passed _and_ the current context
/// is non-federated. Add a suggestion to require a --convert flag.
async fn ensure_federated_or_converting(
    input: &SubgraphPublishInput,
    client: &StudioClient,
) -> Result<(), RoverClientError> {
    if input.convert_to_federated_graph {
        return Ok(());
    }
    let graph_ref = input.graph_ref.clone();
    // first, check if the variant exists _at all_
    // if it doesn't exist, there is no graph schema to "convert"
    // so don't require --convert in this case, just publish the subgraph
    let variant_exists = variant::run(
        VariantListInput {
            graph_ref: graph_ref.clone(),
        },
        client,
    )
    .await
    .is_ok();

    if variant_exists {
        // check if subgraphs have ever been published to this graph ref
        let is_federated = is_federated::run(
            IsFederatedInput {
                graph_ref: graph_ref.clone(),
            },
            client,
        )
        .await?;

        if !is_federated {
            return Err(RoverClientError::ExpectedFederatedGraph {
                graph_ref,
                can_operation_convert: true,
            });
        }
    } else {
        tracing::debug!(
            "Publishing new subgraph {} to {}",
            &input.subgraph,
            &input.graph_ref
        );
    }
    Ok(())
}

/// Hand-builds a Studio launch URL for a downstream contract-variant launch.
/// The source launch's own URL comes directly from the mutation's
/// `launchUrl` field instead -- unlike `graph publish`, `subgraph publish`'s
/// mutation already returns it.
fn launch_url(graph_id: &str, launch_id: &str) -> String {
    format!("https://studio.apollographql.com/graph/{graph_id}/launches/{launch_id}")
}

/// Polls a launch (and its downstream contract-variant launches) until every
/// one of them leaves `LAUNCH_INITIATED`. A launch that isn't visible yet
/// (`LaunchPoll::NotFound` -- expected immediately after the mutation that
/// created it, before Studio's read path catches up) keeps the loop going
/// rather than failing; if it's still not visible once `checks_timeout_seconds`
/// elapses, this surfaces as a `LaunchTimeoutError` like any other launch
/// that never finished.
async fn poll_launch(
    graph_ref: &GraphRef,
    launch_id: &str,
    client: &StudioClient,
    checks_timeout_seconds: u64,
) -> Result<LaunchSnapshot, RoverClientError> {
    let url = launch_url(graph_ref.graph_id(), launch_id);
    let input = LaunchStatusInput {
        graph_ref: graph_ref.clone(),
        launch_id: launch_id.to_string(),
    };
    let mut status_service = poll_until_complete(
        SubgraphPublishLaunchStatus::new(
            client
                .studio_graphql_service()
                .map_err(|err| RoverClientError::ServiceReady(Box::new(err)))?,
        ),
        Duration::from_secs(5),
        Duration::from_secs(checks_timeout_seconds),
        move || RoverClientError::LaunchTimeoutError {
            url: Some(url.clone()),
        },
    );
    match status_service.ready().await?.call(input).await? {
        LaunchPoll::Found(snapshot) => Ok(snapshot),
        // Unreachable in practice: `LaunchPoll::NotFound` always reports
        // `SimplePollOutcome::Incomplete`, so `poll_until_complete` never
        // returns it as a final `Ok` -- it either keeps polling or times out
        // above. Kept as a non-panicking fallback in case that invariant
        // ever changes.
        LaunchPoll::NotFound => Err(RoverClientError::LaunchNotFound {
            graph_ref: graph_ref.clone(),
            launch_id: launch_id.to_string(),
        }),
    }
}

/// The (launch_status, launch_superseded, downstream_launches) report built
/// from a finished launch snapshot -- see `LaunchesReport::new`.
struct LaunchesReport {
    launch_status: Option<LaunchStatus>,
    launch_superseded: bool,
    downstream_launches: Vec<DownstreamLaunch>,
}

impl LaunchesReport {
    /// Builds the launches report from a finished launch snapshot. Always
    /// fully populated once a launch was polled -- including a `FAILED`
    /// status, which is reported as data here rather than as an error (see
    /// `run`'s doc comment). A superseded launch keeps `status == INITIATED`
    /// forever per the API; `superseded` is the only way to tell it apart
    /// from one still genuinely in flight.
    fn new(snapshot: LaunchSnapshot) -> Self {
        let downstream_launches = snapshot
            .downstream_launches
            .into_iter()
            .map(|launch| DownstreamLaunch {
                url: launch_url(&launch.graph_id, &launch.launch_id),
                graph_id: launch.graph_id,
                variant_name: launch.variant_name,
                status: launch.status,
                superseded: launch.superseded,
            })
            .collect();
        Self {
            launch_status: Some(snapshot.status),
            launch_superseded: snapshot.superseded,
            downstream_launches,
        }
    }
}

fn get_publish_response_from_data(
    data: ResponseData,
    graph_ref: GraphRef,
) -> Result<UpdateResponse, RoverClientError> {
    let graph = data
        .graph
        .ok_or(RoverClientError::GraphNotFound { graph_ref })?;

    graph
        .publish_subgraph
        .ok_or(RoverClientError::MalformedResponse {
            null_field: "service.upsertImplementingServiceAndTriggerComposition".to_string(),
        })
}

fn build_response(
    publish_response: UpdateResponse,
    launch_status: Option<LaunchStatus>,
    launch_superseded: bool,
    downstream_launches: Vec<DownstreamLaunch>,
) -> SubgraphPublishResponse {
    let build_errors: BuildErrors = publish_response
        .errors
        .iter()
        .filter_map(|error| {
            error.as_ref().map(|e| {
                BuildError::composition_error(e.code.clone(), Some(e.message.clone()), None, None)
            })
        })
        .collect();

    SubgraphPublishResponse {
        api_schema_hash: match publish_response.composition_config {
            Some(config) => Some(config.schema_hash),
            None => None,
        },
        supergraph_was_updated: publish_response.did_update_gateway,
        subgraph_was_created: publish_response.service_was_created,
        subgraph_was_updated: publish_response.service_was_updated,
        build_errors,
        launch_cli_copy: publish_response.launch_cli_copy,
        launch_url: publish_response.launch_url,
        launch_status,
        launch_superseded,
        downstream_launches,
    }
}

#[cfg(test)]
mod tests {
    use rstest::{fixture, rstest};
    use serde_json::json;
    use speculoos::prelude::*;

    use super::*;
    #[test]
    fn build_response_works_with_composition_errors() {
        let json_response = json!({
            "compositionConfig": { "schemaHash": "5gf564" },
            "errors": [
                {
                    "message": "[Accounts] User -> build error",
                    "code": null
                },
                null, // this is technically allowed in the types
                {
                    "message": "[Products] Product -> another one",
                    "code": "ERROR"
                }
            ],
            "didUpdateGateway": false,
            "serviceWasCreated": true,
            "serviceWasUpdated": true
        });
        let update_response: UpdateResponse = serde_json::from_value(json_response).unwrap();
        let output = build_response(update_response, None, false, Vec::new());

        assert_eq!(
            output,
            SubgraphPublishResponse {
                api_schema_hash: Some("5gf564".to_string()),
                build_errors: vec![
                    BuildError::composition_error(
                        None,
                        Some("[Accounts] User -> build error".to_string()),
                        None,
                        None
                    ),
                    BuildError::composition_error(
                        Some("ERROR".to_string()),
                        Some("[Products] Product -> another one".to_string()),
                        None,
                        None
                    )
                ]
                .into(),
                supergraph_was_updated: false,
                subgraph_was_created: true,
                subgraph_was_updated: true,
                launch_url: None,
                launch_cli_copy: None,
                launch_status: None,
                launch_superseded: false,
                downstream_launches: Vec::new(),
            }
        );
    }

    #[test]
    fn build_response_works_with_successful_composition() {
        let json_response = json!({
            "compositionConfig": { "schemaHash": "5gf564" },
            "errors": [],
            "didUpdateGateway": true,
            "serviceWasCreated": true,
            "serviceWasUpdated": true
        });
        let update_response: UpdateResponse = serde_json::from_value(json_response).unwrap();
        let output = build_response(update_response, None, false, Vec::new());

        assert_eq!(
            output,
            SubgraphPublishResponse {
                api_schema_hash: Some("5gf564".to_string()),
                build_errors: BuildErrors::new(),
                supergraph_was_updated: true,
                subgraph_was_created: true,
                subgraph_was_updated: true,
                launch_url: None,
                launch_cli_copy: None,
                launch_status: None,
                launch_superseded: false,
                downstream_launches: Vec::new(),
            }
        );
    }

    // I think this case can happen when there are failures on the initial publish
    // before composing? No service hash to return, and serviceWasCreated: false
    #[test]
    fn build_response_works_with_failure_and_no_hash() {
        let json_response = json!({
            "compositionConfig": null,
            "errors": [{
                "message": "[Accounts] -> Things went really wrong",
                "code": null
            }],
            "didUpdateGateway": false,
            "serviceWasCreated": false,
            "serviceWasUpdated": true
        });
        let update_response: UpdateResponse = serde_json::from_value(json_response).unwrap();
        let output = build_response(update_response, None, false, Vec::new());

        assert_eq!(
            output,
            SubgraphPublishResponse {
                api_schema_hash: None,
                build_errors: vec![BuildError::composition_error(
                    None,
                    Some("[Accounts] -> Things went really wrong".to_string()),
                    None,
                    None
                )]
                .into(),
                supergraph_was_updated: false,
                subgraph_was_created: false,
                subgraph_was_updated: true,
                launch_url: None,
                launch_cli_copy: None,
                launch_status: None,
                launch_superseded: false,
                downstream_launches: Vec::new(),
            }
        );
    }

    #[test]
    fn build_response_works_with_successful_composition_and_launch() {
        let json_response = json!({
            "compositionConfig": { "schemaHash": "5gf564" },
            "errors": [],
            "didUpdateGateway": true,
            "serviceWasCreated": true,
            "serviceWasUpdated": true,
            "launchUrl": "test.com/launchurl",
            "launchCliCopy": "You can monitor this launch in Apollo Studio: test.com/launchurl",
        });
        let update_response: UpdateResponse = serde_json::from_value(json_response).unwrap();
        let output = build_response(update_response, None, false, Vec::new());

        assert_eq!(
            output,
            SubgraphPublishResponse {
                api_schema_hash: Some("5gf564".to_string()),
                build_errors: BuildErrors::new(),
                supergraph_was_updated: true,
                subgraph_was_created: true,
                subgraph_was_updated: true,
                launch_url: Some("test.com/launchurl".to_string()),
                launch_cli_copy: Some(
                    "You can monitor this launch in Apollo Studio: test.com/launchurl".to_string()
                ),
                launch_status: None,
                launch_superseded: false,
                downstream_launches: Vec::new(),
            }
        );
    }

    #[test]
    fn build_response_works_with_unmodified_subgraph() {
        let json_response = json!({
            "compositionConfig": { "schemaHash": "5gf564" },
            "errors": [],
            "didUpdateGateway": false,
            "serviceWasCreated": false,
            "serviceWasUpdated": false
        });
        let update_response: UpdateResponse = serde_json::from_value(json_response).unwrap();
        let output = build_response(update_response, None, false, Vec::new());

        assert_eq!(
            output,
            SubgraphPublishResponse {
                api_schema_hash: Some("5gf564".to_string()),
                build_errors: BuildErrors::new(),
                supergraph_was_updated: false,
                subgraph_was_created: false,
                subgraph_was_updated: false,
                launch_url: None,
                launch_cli_copy: None,
                launch_status: None,
                launch_superseded: false,
                downstream_launches: Vec::new(),
            }
        );
    }

    #[fixture]
    fn mock_graph_ref() -> GraphRef {
        GraphRef::new("mygraph", Some("current")).unwrap()
    }

    fn test_client(server_url: &str) -> StudioClient {
        use std::time::Duration as StdDuration;

        use houston::{Credential, CredentialOrigin};
        use reqwest::Client as ReqwestClient;

        StudioClient::new(
            Credential {
                api_key: "test".to_string(),
                origin: CredentialOrigin::EnvVar,
                expires_at: None,
            },
            server_url,
            "test-version",
            false,
            ReqwestClient::new(),
            StdDuration::from_secs(1),
        )
    }

    #[fixture]
    fn test_input(mock_graph_ref: GraphRef) -> SubgraphPublishInput {
        SubgraphPublishInput {
            graph_ref: mock_graph_ref,
            subgraph: "subgraph".to_string(),
            url: Some("http://example.com".to_string()),
            schema: "type Query { hello: String }".to_string(),
            git_context: crate::shared::GitContext {
                branch: None,
                commit: None,
                author: None,
                remote_url: None,
            },
            convert_to_federated_graph: false,
            changelog_message: None,
        }
    }

    /// Used only by polling tests (`launch_poll_timeout_seconds: Some(_)`),
    /// so the mock also asserts the mutation actually requested `SYNC`
    /// downstream-launch initiation -- a regression that stopped setting it
    /// would fail via an unmatched request rather than silently passing.
    fn mutation_mock_with_launch(server: &httpmock::MockServer) {
        use httpmock::prelude::*;

        server.mock(|when, then| {
            when.method(POST)
                .body_includes("SubgraphPublishMutation")
                .body_includes(r#""downstream_launch_initiation":"SYNC""#);
            then.status(200).json_body(serde_json::json!({
                "data": { "graph": { "publishSubgraph": {
                    "compositionConfig": { "schemaHash": "5gf564" },
                    "errors": [],
                    "didUpdateGateway": true,
                    "serviceWasCreated": false,
                    "serviceWasUpdated": true,
                    "launch": { "id": "launch-1" },
                    "launchUrl": "https://studio.apollographql.com/graph/mygraph/launches/launch-1",
                    "launchCliCopy": null
                } } }
            }));
        });
    }

    #[rstest]
    #[tokio::test]
    async fn run_reports_no_launches_when_publish_has_no_launch(test_input: SubgraphPublishInput) {
        use httpmock::prelude::*;

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(POST).body_includes("SubgraphPublishMutation");
            then.status(200).json_body(serde_json::json!({
                "data": { "graph": { "publishSubgraph": {
                    "compositionConfig": { "schemaHash": "5gf564" },
                    "errors": [],
                    "didUpdateGateway": true,
                    "serviceWasCreated": false,
                    "serviceWasUpdated": true,
                    "launch": null,
                    "launchUrl": null,
                    "launchCliCopy": null,
                    "isNewLaunch": true
                } } }
            }));
        });

        let response = run(test_input, &test_client(&server.url("/")), Some(30))
            .await
            .unwrap();

        assert_that!(response.launch_status).is_none();
        assert_that!(response.downstream_launches).is_equal_to(Vec::new());
    }

    /// Composition errors skip polling even when the mutation also returned
    /// a launch id -- a broken schema shouldn't make the caller wait on a
    /// launch poll before seeing the errors. No `SubgraphPublishLaunchStatusQuery`
    /// mock is registered, so a regression that polls anyway would fail this
    /// test via an unmatched request.
    #[rstest]
    #[tokio::test]
    async fn run_skips_polling_when_there_are_composition_errors(test_input: SubgraphPublishInput) {
        use httpmock::prelude::*;

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(POST).body_includes("SubgraphPublishMutation");
            then.status(200).json_body(serde_json::json!({
                "data": { "graph": { "publishSubgraph": {
                    "compositionConfig": null,
                    "errors": [{
                        "message": "[Accounts] -> Things went really wrong",
                        "code": null
                    }],
                    "didUpdateGateway": false,
                    "serviceWasCreated": false,
                    "serviceWasUpdated": false,
                    "launch": { "id": "launch-1" },
                    "launchUrl": "https://studio.apollographql.com/graph/mygraph/launches/launch-1",
                    "launchCliCopy": null
                } } }
            }));
        });

        let response = run(test_input, &test_client(&server.url("/")), Some(30))
            .await
            .unwrap();

        assert_that!(response.launch_status).is_none();
        assert_that!(response.downstream_launches).is_equal_to(Vec::new());
    }

    /// `None` skips polling entirely regardless of whether the mutation
    /// triggered a launch. No `SubgraphPublishLaunchStatusQuery`
    /// mock is registered, so a regression that polls anyway would fail this
    /// test via an unmatched request; the mutation mock additionally asserts
    /// `ASYNC` was requested, so a regression that kept sending `SYNC`
    /// (reintroducing the server-side wait this exists to avoid) fails the
    /// same way.
    #[rstest]
    #[tokio::test]
    async fn run_skips_polling_when_launch_poll_timeout_seconds_is_none(
        test_input: SubgraphPublishInput,
    ) {
        use httpmock::prelude::*;

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(POST)
                .body_includes("SubgraphPublishMutation")
                .body_includes(r#""downstream_launch_initiation":"ASYNC""#);
            then.status(200).json_body(serde_json::json!({
                "data": { "graph": { "publishSubgraph": {
                    "compositionConfig": { "schemaHash": "5gf564" },
                    "errors": [],
                    "didUpdateGateway": true,
                    "serviceWasCreated": false,
                    "serviceWasUpdated": true,
                    "launch": { "id": "launch-1" },
                    "launchUrl": "https://studio.apollographql.com/graph/mygraph/launches/launch-1",
                    "launchCliCopy": null
                } } }
            }));
        });

        let response = run(test_input, &test_client(&server.url("/")), None)
            .await
            .unwrap();

        assert_that!(response.launch_status).is_none();
        assert_that!(response.launch_superseded).is_false();
        assert_that!(response.downstream_launches).is_equal_to(Vec::new());
    }

    #[rstest]
    #[tokio::test]
    async fn run_polls_and_reports_triggered_downstream_launches(test_input: SubgraphPublishInput) {
        use httpmock::prelude::*;

        let server = MockServer::start_async().await;
        mutation_mock_with_launch(&server);
        server.mock(|when, then| {
            when.method(POST)
                .body_includes("SubgraphPublishLaunchStatusQuery");
            then.status(200).json_body(serde_json::json!({
                "data": { "graph": { "variant": { "launch": {
                    "id": "launch-1",
                    "graphId": "mygraph",
                    "graphVariant": "current",
                    "status": "LAUNCH_COMPLETED",
                    "supersededAt": null,
                    "downstreamLaunches": [
                        {
                            "id": "launch-2",
                            "graphId": "mygraph",
                            "graphVariant": "mobile",
                            "status": "LAUNCH_COMPLETED",
                            "supersededAt": null
                        }
                    ]
                } } } }
            }));
        });

        let response = run(test_input, &test_client(&server.url("/")), Some(30))
            .await
            .unwrap();

        assert_that!(response.launch_status).is_equal_to(Some(LaunchStatus::COMPLETED));
        assert_that!(response.downstream_launches).is_equal_to(vec![DownstreamLaunch {
            graph_id: "mygraph".to_string(),
            variant_name: "mobile".to_string(),
            status: LaunchStatus::COMPLETED,
            superseded: false,
            url: "https://studio.apollographql.com/graph/mygraph/launches/launch-2".to_string(),
        }]);
    }

    /// A failed downstream launch is reported as data (not an `Err`) -- the
    /// subgraph publish itself already succeeded by the time this is known.
    #[rstest]
    #[tokio::test]
    async fn run_reports_a_failed_downstream_launch_as_data(test_input: SubgraphPublishInput) {
        use httpmock::prelude::*;

        let server = MockServer::start_async().await;
        mutation_mock_with_launch(&server);
        server.mock(|when, then| {
            when.method(POST)
                .body_includes("SubgraphPublishLaunchStatusQuery");
            then.status(200).json_body(serde_json::json!({
                "data": { "graph": { "variant": { "launch": {
                    "id": "launch-1",
                    "graphId": "mygraph",
                    "graphVariant": "current",
                    "status": "LAUNCH_COMPLETED",
                    "supersededAt": null,
                    "downstreamLaunches": [
                        {
                            "id": "launch-2",
                            "graphId": "mygraph",
                            "graphVariant": "mobile",
                            "status": "LAUNCH_FAILED",
                            "supersededAt": null
                        }
                    ]
                } } } }
            }));
        });

        let response = run(test_input, &test_client(&server.url("/")), Some(30))
            .await
            .unwrap();

        assert_that!(response.launch_status).is_equal_to(Some(LaunchStatus::COMPLETED));
        assert_that!(response.downstream_launches).is_equal_to(vec![DownstreamLaunch {
            graph_id: "mygraph".to_string(),
            variant_name: "mobile".to_string(),
            status: LaunchStatus::FAILED,
            superseded: false,
            url: "https://studio.apollographql.com/graph/mygraph/launches/launch-2".to_string(),
        }]);
    }

    /// A launch that gets superseded by a later concurrent publish keeps
    /// `status == LAUNCH_INITIATED` forever per the schema -- `run` must
    /// treat that as terminal (not spin until `LaunchTimeoutError`), and
    /// report the supersession as data.
    #[rstest]
    #[tokio::test]
    async fn run_reports_a_superseded_launch_as_data_instead_of_timing_out(
        test_input: SubgraphPublishInput,
    ) {
        use httpmock::prelude::*;

        let server = MockServer::start_async().await;
        mutation_mock_with_launch(&server);
        server.mock(|when, then| {
            when.method(POST)
                .body_includes("SubgraphPublishLaunchStatusQuery");
            then.status(200).json_body(serde_json::json!({
                "data": { "graph": { "variant": { "launch": {
                    "id": "launch-1",
                    "graphId": "mygraph",
                    "graphVariant": "current",
                    "status": "LAUNCH_INITIATED",
                    "supersededAt": "2024-01-01T00:00:00Z",
                    "downstreamLaunches": []
                } } } }
            }));
        });

        let response = run(test_input, &test_client(&server.url("/")), Some(30))
            .await
            .unwrap();

        assert_that!(response.launch_status).is_equal_to(Some(LaunchStatus::INITIATED));
        assert_that!(response.launch_superseded).is_true();
    }

    fn launch_result(json: serde_json::Value) -> LaunchResult {
        serde_json::from_value(json).unwrap()
    }

    fn completed_launches() -> LaunchesReport {
        LaunchesReport {
            launch_status: Some(LaunchStatus::COMPLETED),
            launch_superseded: false,
            downstream_launches: Vec::new(),
        }
    }

    #[test]
    fn build_async_response_reports_a_created_subgraph() {
        let result = launch_result(json!({
            "isPublished": true,
            "subgraphChanges": [{ "name": "subgraph", "type": "ADDITION" }],
            "build": { "result": {
                "__typename": "BuildSuccess",
                "coreSchema": { "apiHash": "5gf564" }
            } }
        }));

        let response = build_async_response(
            "subgraph",
            true,
            None,
            None,
            Some(completed_launches()),
            Some(result),
        );

        assert_that!(response.api_schema_hash).is_equal_to(Some("5gf564".to_string()));
        assert_that!(response.supergraph_was_updated).is_true();
        assert_that!(response.subgraph_was_created).is_true();
        assert_that!(response.subgraph_was_updated).is_true();
        assert_that!(response.build_errors.is_empty()).is_true();
        assert_that!(response.launch_status).is_equal_to(Some(LaunchStatus::COMPLETED));
    }

    /// A variant's first launch has no previous launch to diff against, so
    /// GraphOS returns `null` subgraph changes.
    #[test]
    fn build_async_response_reports_a_subgraph_in_a_variants_first_launch_as_created() {
        let result = launch_result(json!({
            "isPublished": true,
            "subgraphChanges": null,
            "build": { "result": {
                "__typename": "BuildSuccess",
                "coreSchema": { "apiHash": "5gf564" }
            } }
        }));

        let response = build_async_response(
            "subgraph",
            true,
            None,
            None,
            Some(completed_launches()),
            Some(result),
        );

        assert_that!(response.subgraph_was_created).is_true();
        assert_that!(response.subgraph_was_updated).is_true();
        assert_that!(response.supergraph_was_updated).is_true();
    }

    #[test]
    fn build_async_response_ignores_changes_to_other_subgraphs() {
        let result = launch_result(json!({
            "isPublished": false,
            "subgraphChanges": [{ "name": "other", "type": "MODIFICATION" }],
            "build": null
        }));

        let response = build_async_response(
            "subgraph",
            true,
            None,
            None,
            Some(completed_launches()),
            Some(result),
        );

        assert_that!(response.subgraph_was_created).is_false();
        assert_that!(response.subgraph_was_updated).is_false();
        assert_that!(response.supergraph_was_updated).is_false();
    }

    /// A reused launch belongs to an earlier publish, so its subgraph changes
    /// and publish aren't reported as this publish's, but its build result is.
    #[test]
    fn build_async_response_reports_a_reused_launch_as_not_updated() {
        let result = launch_result(json!({
            "isPublished": true,
            "subgraphChanges": [{ "name": "subgraph", "type": "MODIFICATION" }],
            "build": { "result": {
                "__typename": "BuildSuccess",
                "coreSchema": { "apiHash": "5gf564" }
            } }
        }));

        let response = build_async_response(
            "subgraph",
            false,
            None,
            None,
            Some(completed_launches()),
            Some(result),
        );

        assert_that!(response.subgraph_was_created).is_false();
        assert_that!(response.subgraph_was_updated).is_false();
        assert_that!(response.supergraph_was_updated).is_false();
        assert_that!(response.api_schema_hash).is_equal_to(Some("5gf564".to_string()));
        assert_that!(response.launch_status).is_equal_to(Some(LaunchStatus::COMPLETED));
    }

    /// Composition errors come back as build errors with no launch status,
    /// the way `run` reports them, so the CLI prints them the same way.
    #[test]
    fn build_async_response_reports_composition_errors_as_build_errors() {
        let result = launch_result(json!({
            "isPublished": false,
            "subgraphChanges": [{ "name": "subgraph", "type": "MODIFICATION" }],
            "build": { "result": {
                "__typename": "BuildFailure",
                "errorMessages": [
                    { "code": "ERROR", "message": "[Products] Product -> another one" }
                ]
            } }
        }));
        let failed_launch = LaunchesReport {
            launch_status: Some(LaunchStatus::FAILED),
            launch_superseded: false,
            downstream_launches: Vec::new(),
        };

        let response = build_async_response(
            "subgraph",
            true,
            None,
            None,
            Some(failed_launch),
            Some(result),
        );

        assert_that!(response.build_errors).is_equal_to(BuildErrors::from(vec![
            BuildError::composition_error(
                Some("ERROR".to_string()),
                Some("[Products] Product -> another one".to_string()),
                None,
                None,
            ),
        ]));
        assert_that!(response.api_schema_hash).is_none();
        assert_that!(response.subgraph_was_updated).is_true();
        assert_that!(response.launch_status).is_none();
    }

    #[rstest]
    #[tokio::test]
    async fn run_async_polls_the_launch_and_reads_its_result(test_input: SubgraphPublishInput) {
        use httpmock::prelude::*;

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(POST)
                .body_includes("SubgraphPublishAsyncMutation")
                .body_includes(r#""name":"subgraph""#);
            then.status(200).json_body(json!({
                "data": { "graph": { "publishSubgraphsAsyncBuild": {
                    "launch": { "id": "launch-1" },
                    "launchUrl": "https://studio.apollographql.com/graph/mygraph/launches/launch-1",
                    "launchCliCopy": null,
                    "isNewLaunch": true
                } } }
            }));
        });
        server.mock(|when, then| {
            when.method(POST)
                .body_includes("SubgraphPublishLaunchStatusQuery");
            then.status(200).json_body(json!({
                "data": { "graph": { "variant": { "launch": {
                    "id": "launch-1",
                    "graphId": "mygraph",
                    "graphVariant": "current",
                    "status": "LAUNCH_COMPLETED",
                    "supersededAt": null,
                    "downstreamLaunches": []
                } } } }
            }));
        });
        server.mock(|when, then| {
            when.method(POST)
                .body_includes("SubgraphPublishLaunchResultQuery");
            then.status(200).json_body(json!({
                "data": { "graph": { "variant": { "launch": {
                    "isPublished": true,
                    "subgraphChanges": [{ "name": "subgraph", "type": "MODIFICATION" }],
                    "build": { "result": {
                        "__typename": "BuildSuccess",
                        "coreSchema": { "apiHash": "5gf564" }
                    } }
                } } } }
            }));
        });

        let response = run_async(test_input, &test_client(&server.url("/")), 30)
            .await
            .unwrap();

        assert_that!(response).is_equal_to(SubgraphPublishResponse {
            api_schema_hash: Some("5gf564".to_string()),
            supergraph_was_updated: true,
            subgraph_was_created: false,
            subgraph_was_updated: true,
            build_errors: BuildErrors::new(),
            launch_url: Some(
                "https://studio.apollographql.com/graph/mygraph/launches/launch-1".to_string(),
            ),
            launch_cli_copy: None,
            launch_status: Some(LaunchStatus::COMPLETED),
            launch_superseded: false,
            downstream_launches: Vec::new(),
        });
    }
}
