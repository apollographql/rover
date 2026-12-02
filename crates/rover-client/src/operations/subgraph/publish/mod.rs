mod runner;
mod service;
mod types;

use graphql_client::GraphQLQuery;
pub use runner::{run, run_async};
pub use types::{SubgraphPublishInput, SubgraphPublishResponse};

type Timestamp = String;

/// The shortest time `run_async` callers poll a publish's launch for. Longer
/// than a build attempt can run today, so the build service's limit can change
/// without a Rover release.
pub const ASYNC_PUBLISH_LAUNCH_TIMEOUT_SECONDS: u64 = 30 * 60;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "src/operations/subgraph/publish/launch_status_query.graphql",
    schema_path = ".schema/schema.graphql",
    response_derives = "Eq, PartialEq, Debug, Serialize, Deserialize, Clone",
    deprecated = "warn"
)]
/// A lightweight poll query for a launch (and its downstream contract-variant
/// launches) triggered by a `subgraph publish`.
pub(crate) struct SubgraphPublishLaunchStatusQuery;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "src/operations/subgraph/publish/launch_result_query.graphql",
    schema_path = ".schema/schema.graphql",
    response_derives = "Eq, PartialEq, Debug, Serialize, Deserialize, Clone",
    deprecated = "warn"
)]
/// Reads a finished launch's build result and subgraph changes, which
/// `publishSubgraphsAsyncBuild` doesn't return the way `publishSubgraph` does.
pub(crate) struct SubgraphPublishLaunchResultQuery;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "src/operations/subgraph/publish/publish_async_mutation.graphql",
    schema_path = ".schema/schema.graphql",
    response_derives = "Eq, PartialEq, Debug, Serialize, Deserialize",
    deprecated = "warn"
)]
/// Publishes a subgraph and returns the launch it started without waiting
/// for the supergraph build.
pub(crate) struct SubgraphPublishAsyncMutation;
