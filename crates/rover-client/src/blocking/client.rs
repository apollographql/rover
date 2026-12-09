use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

use backon::Retryable;
use graphql_client::{Error as GraphQLError, GraphQLQuery, Response as GraphQLResponse};
use reqwest::{
    header::{HeaderMap, HeaderValue},
    Client as ReqwestClient, Response, StatusCode,
};
use rover_graphql::CredentialRejection;
use rover_http::{
    retry::is_retryable_status,
    trace::{log_attempt_outcome, stamp, TraceId},
};

use crate::error::{EndpointKind, RoverClientError};

pub(crate) const JSON_CONTENT_TYPE: &str = "application/json";

/// Statuses where Studio is rejecting the credential itself.
///
/// `403 Forbidden` is deliberately absent: it means the credential authenticated fine but isn't
/// permitted to do this, which fixing the key won't solve.
const CREDENTIAL_REJECTED_STATUSES: [StatusCode; 2] =
    [StatusCode::UNAUTHORIZED, StatusCode::NOT_ACCEPTABLE];

/// Represents a generic GraphQL client for making http requests.
pub struct GraphQLClient {
    graphql_endpoint: String,
    client: ReqwestClient,
    retry_period: Duration,
    trace_id: Option<TraceId>,
}

impl GraphQLClient {
    /// Construct a new [Client] from a `graphql_endpoint`.
    /// This client is used for generic GraphQL requests, such as introspection.
    pub fn new(
        graphql_endpoint: &str,
        client: ReqwestClient,
        retry_period: Duration,
    ) -> GraphQLClient {
        GraphQLClient {
            graphql_endpoint: graphql_endpoint.to_string(),
            client,
            retry_period,
            trace_id: None,
        }
    }

    /// Sends a `traceparent` header with `trace_id` on every attempt of every request.
    ///
    /// Only Platform API clients should do this: a client for any other endpoint, like a
    /// customer's own subgraph being introspected, must not carry trace headers.
    pub(crate) const fn with_trace_id(mut self, trace_id: TraceId) -> GraphQLClient {
        self.trace_id = Some(trace_id);
        self
    }

    /// Client method for making a GraphQL request.
    ///
    /// Takes one argument, `variables`. Returns an optional response.
    /// Automatically retries requests.
    pub async fn post<Q>(
        &self,
        variables: Q::Variables,
        header_map: &mut HeaderMap,
        endpoint_kind: EndpointKind,
    ) -> Result<Q::ResponseData, RoverClientError>
    where
        Q: GraphQLQuery,
    {
        let request_body = self.get_request_body::<Q>(variables)?;
        header_map.append("Content-Type", HeaderValue::from_str(JSON_CONTENT_TYPE)?);
        let response = self
            .execute(request_body, header_map, true, endpoint_kind)
            .await;
        GraphQLClient::handle_response::<Q>(response?, endpoint_kind).await
    }

    /// Client method for making a GraphQL request.
    ///
    /// Takes one argument, `variables`. Returns an optional response.
    /// Does not automatically retry requests.
    pub async fn post_no_retry<Q>(
        &self,
        variables: Q::Variables,
        header_map: &mut HeaderMap,
        endpoint_kind: EndpointKind,
    ) -> Result<Q::ResponseData, RoverClientError>
    where
        Q: GraphQLQuery,
    {
        let request_body = self.get_request_body::<Q>(variables)?;
        header_map.append("Content-Type", HeaderValue::from_str(JSON_CONTENT_TYPE)?);
        let response = self
            .execute(request_body, header_map, false, endpoint_kind)
            .await;
        GraphQLClient::handle_response::<Q>(response?, endpoint_kind).await
    }

    fn get_request_body<Q: GraphQLQuery>(
        &self,
        variables: Q::Variables,
    ) -> Result<String, RoverClientError> {
        let body = Q::build_query(variables);
        Ok(serde_json::to_string(&body)?)
    }

    async fn execute(
        &self,
        request_body: String,
        header_map: &HeaderMap,
        should_retry: bool,
        endpoint_kind: EndpointKind,
    ) -> Result<Response, RoverClientError> {
        enum BackoffError<E> {
            Permanent(E),
            Transient(E),
        }

        tracing::trace!(request_headers = ?header_map);
        tracing::debug!("Request Body: {}", request_body);
        let attempts = AtomicU32::new(0);
        let graphql_operation = || async {
            // Built inside the operation so that each attempt, including each retry, gets a
            // new parent ID and says how many attempts came before it.
            let retries = attempts.fetch_add(1, Ordering::Relaxed);
            let mut headers = header_map.clone();
            let span_context = self
                .trace_id
                .and_then(|trace_id| stamp(trace_id, retries, &mut headers));
            let response = self
                .client
                .post(&self.graphql_endpoint)
                .headers(headers)
                .body(request_body.clone())
                .send()
                .await;

            if let Some(span_context) = &span_context {
                log_attempt_outcome(
                    span_context,
                    retries,
                    response
                        .as_ref()
                        .map(|response| response.status())
                        .map_err(|error| error as &(dyn std::error::Error + 'static)),
                );
            }

            match response {
                Err(client_error) => {
                    if client_error.is_timeout() || client_error.is_connect() {
                        Err(BackoffError::Transient(client_error))
                    } else if client_error.is_body()
                        || client_error.is_decode()
                        || client_error.is_builder()
                        || client_error.is_redirect()
                    {
                        Err(BackoffError::Permanent(client_error))
                    } else if client_error.is_request() {
                        if let Some(hyper_error) =
                            get_source_error_type::<hyper::Error>(&client_error)
                        {
                            if hyper_error.is_incomplete_message() {
                                Err(BackoffError::Transient(client_error))
                            } else {
                                Err(BackoffError::Permanent(client_error))
                            }
                        } else {
                            Err(BackoffError::Permanent(client_error))
                        }
                    } else {
                        Err(BackoffError::Permanent(client_error))
                    }
                }
                Ok(success) => {
                    if let Err(status_error) = success.error_for_status_ref() {
                        if let Some(response_status) = status_error.status() {
                            if response_status.is_server_error()
                                || response_status.is_client_error()
                                || response_status.is_redirection()
                            {
                                if is_retryable_status(response_status) {
                                    Err(BackoffError::Transient(status_error))
                                } else {
                                    // Deliberately only `400`: a response that rejected our
                                    // credential is the last place to widen debug logging.
                                    if matches!(response_status, StatusCode::BAD_REQUEST) {
                                        if let Ok(text) = success.text().await {
                                            tracing::debug!("{}", text);
                                        }
                                    }
                                    Err(BackoffError::Permanent(status_error))
                                }
                            } else {
                                Err(BackoffError::Permanent(status_error))
                            }
                        } else {
                            Err(BackoffError::Permanent(status_error))
                        }
                    } else {
                        Ok(success)
                    }
                }
            }
        };

        if should_retry {
            let backoff_strategy = backon::ExponentialBuilder::default()
                .with_min_delay(Duration::from_millis(500))
                .with_max_delay(Duration::from_secs(60))
                .with_factor(1.5)
                .without_max_times()
                .with_jitter();

            let start = Instant::now();
            graphql_operation
                .retry(backoff_strategy)
                .when(|e| {
                    matches!(e, BackoffError::Transient(_)) && start.elapsed() < self.retry_period
                })
                .await
        } else {
            graphql_operation().await
        }
        .map_err(|e| match e {
            BackoffError::Permanent(reqwest_error) | BackoffError::Transient(reqwest_error) => {
                // A credential rejected by status never reaches the GraphQL body handler, so
                // it has to be recognized here too.
                let credential_rejected = endpoint_kind == EndpointKind::ApolloStudio
                    && reqwest_error
                        .status()
                        .is_some_and(|status| CREDENTIAL_REJECTED_STATUSES.contains(&status));
                if credential_rejected {
                    RoverClientError::InvalidKey
                } else {
                    RoverClientError::SendRequest {
                        source: reqwest_error,
                        endpoint_kind,
                    }
                }
            }
        })
    }

    /// To be used internally or by other implementations of a GraphQL client.
    ///
    /// This fn tries to parse the JSON response from a GraphQL server. It will
    /// error if the JSON can't be parsed or if there are any graphql errors
    /// in the JSON body (in body.errors). If there are no errors, but an empty
    /// body.data, it will also error, as this shouldn't be possible.
    ///
    /// If successful, it will return body.data, unwrapped
    pub(crate) async fn handle_response<Q: GraphQLQuery>(
        response: Response,
        endpoint_kind: EndpointKind,
    ) -> Result<Q::ResponseData, RoverClientError> {
        let response_status = response.status();
        tracing::debug!(response_status = ?response_status, response_headers = ?response.headers());
        match response.json::<GraphQLResponse<Q::ResponseData>>().await {
            Ok(response_body) => {
                if let Some(response_body_errors) = response_body.errors {
                    handle_graphql_body_errors(response_body_errors, endpoint_kind)?;
                }
                match response_status {
                    StatusCode::OK => {
                        response_body
                            .data
                            .ok_or_else(|| RoverClientError::MalformedResponse {
                                null_field: "data".to_string(),
                            })
                    }
                    status_code => Err(RoverClientError::ClientError {
                        msg: status_code.to_string(),
                    }),
                }
            }
            Err(e) => {
                if response_status.is_success() {
                    Err(RoverClientError::SendRequest {
                        source: e,
                        endpoint_kind,
                    })
                } else {
                    Err(RoverClientError::ClientError {
                        msg: response_status.to_string(),
                    })
                }
            }
        }
    }
}

fn handle_graphql_body_errors(
    errors: Vec<GraphQLError>,
    endpoint_kind: EndpointKind,
) -> Result<(), RoverClientError> {
    if errors.is_empty() {
        Ok(())
    } else {
        tracing::debug!("GraphQL response errors: {:?}", errors);
        // Studio words a credential rejection several ways (a 406 status message, "Unauthorized",
        // "Invalid credentials"), and none says _why_ the credential was refused, so
        // `StudioClient` refines this where it can. Only Studio speaks this protocol: a
        // customer's own subgraph could return the same messages for unrelated reasons.
        // See https://github.com/apollographql/rover/issues/1171.
        let credential_rejected =
            endpoint_kind == EndpointKind::ApolloStudio && errors.rejects_credential();
        if credential_rejected {
            Err(RoverClientError::InvalidKey)
        } else {
            Err(RoverClientError::GraphQl {
                msg: errors
                    .into_iter()
                    .map(|error| error.message)
                    .collect::<Vec<String>>()
                    .join("\n"),
            })
        }
    }
}

/// Downcasts the given err source into T.
fn get_source_error_type<T: std::error::Error + 'static>(
    err: &dyn std::error::Error,
) -> Option<&T> {
    let mut source = err.source();

    while let Some(err) = source {
        if let Some(hyper_err) = err.downcast_ref::<T>() {
            return Some(hyper_err);
        }

        source = err.source();
    }
    None
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use httpmock::prelude::*;
    use rover_graphql::REJECTED_CREDENTIAL_MESSAGE;
    use rstest::rstest;
    use speculoos::prelude::*;

    use super::*;

    fn rejected_credential_error() -> GraphQLError {
        GraphQLError {
            message: REJECTED_CREDENTIAL_MESSAGE.to_string(),
            locations: None,
            extensions: None,
            path: None,
        }
    }

    #[test]
    fn it_is_ok_on_empty_errors() {
        let errors = vec![];
        assert!(handle_graphql_body_errors(errors, EndpointKind::ApolloStudio).is_ok());
    }

    #[test]
    fn it_returns_invalid_key_when_studio_rejects_the_credential() {
        let error = handle_graphql_body_errors(
            vec![rejected_credential_error()],
            EndpointKind::ApolloStudio,
        )
        .unwrap_err();
        assert!(matches!(error, RoverClientError::InvalidKey));
    }

    #[test]
    fn it_returns_invalid_key_when_the_rejection_is_not_the_first_error() {
        let errors = vec![
            GraphQLError {
                message: "Something went wrong".to_string(),
                locations: None,
                extensions: None,
                path: None,
            },
            rejected_credential_error(),
        ];
        let error = handle_graphql_body_errors(errors, EndpointKind::ApolloStudio).unwrap_err();
        assert!(matches!(error, RoverClientError::InvalidKey));
    }

    #[test]
    fn it_returns_invalid_key_for_a_rejection_message_the_tower_client_also_recognizes() {
        let errors = vec![GraphQLError {
            message: "Unauthorized: Invalid credentials provided".to_string(),
            locations: None,
            extensions: None,
            path: None,
        }];
        let error = handle_graphql_body_errors(errors, EndpointKind::ApolloStudio).unwrap_err();
        assert!(matches!(error, RoverClientError::InvalidKey));
    }

    // Studio also says "Unauthorized" when a valid key lacks a role, which is not a bad key.
    #[rstest]
    #[case::code_in_message("NOT_ALLOWED_BY_USER_ROLE: Unauthorized", None)]
    #[case::code_in_extensions(
        "Unauthorized",
        Some(serde_json::json!({ "code": "NOT_ALLOWED_BY_ACCOUNT_PLAN" }))
    )]
    #[case::request_unauthorized(
        "Unauthorized",
        Some(serde_json::json!({ "code": "REQUEST_UNAUTHORIZED" }))
    )]
    fn it_does_not_blame_the_api_key_when_a_valid_key_lacks_permission(
        #[case] message: &str,
        #[case] extensions: Option<serde_json::Value>,
    ) {
        let errors = vec![GraphQLError {
            message: message.to_string(),
            locations: None,
            extensions: extensions.map(|value| serde_json::from_value(value).unwrap()),
            path: None,
        }];
        let error = handle_graphql_body_errors(errors, EndpointKind::ApolloStudio).unwrap_err();
        assert_that!(error.to_string()).is_equal_to(message.to_string());
    }

    #[test]
    fn it_does_not_blame_the_api_key_for_non_studio_endpoints() {
        let error =
            handle_graphql_body_errors(vec![rejected_credential_error()], EndpointKind::Customer)
                .unwrap_err();
        assert!(matches!(error, RoverClientError::GraphQl { .. }));
    }

    #[test]
    fn it_returns_random_graphql_error() {
        let errors = vec![
            GraphQLError {
                message: "Something went wrong".to_string(),
                locations: None,
                extensions: None,
                path: None,
            },
            GraphQLError {
                message: "Something else went wrong".to_string(),
                locations: None,
                extensions: None,
                path: None,
            },
        ];
        let expected_error = RoverClientError::GraphQl {
            msg: format!("{}\n{}", errors[0].message, errors[1].message),
        }
        .to_string();
        let actual_error = handle_graphql_body_errors(errors, EndpointKind::ApolloStudio)
            .unwrap_err()
            .to_string();
        assert_eq!(actual_error, expected_error);
    }

    #[tokio::test]
    async fn test_successful_response() {
        let server = MockServer::start();
        let success_path = "/throw-me-a-frickin-bone-here";
        let success_mock = server.mock(|when, then| {
            when.method(POST).path(success_path);
            then.status(200).body("I'm the boss. I need the info.");
        });

        let client = ReqwestClient::new();
        let graphql_client =
            GraphQLClient::new(&server.url(success_path), client, Duration::from_secs(3));

        let response = graphql_client
            .execute(
                "{}".to_string(),
                &HeaderMap::new(),
                true,
                EndpointKind::ApolloStudio,
            )
            .await;

        let mock_hits = success_mock.calls();

        assert_eq!(mock_hits, 1);
        assert!(response.is_ok())
    }

    #[tokio::test]
    async fn test_unrecoverable_server_error() {
        let server = MockServer::start();
        let internal_server_error_path = "/this-is-me-in-a-nutshell";
        let internal_server_error_mock = server.mock(|when, then| {
            when.method(POST).path(internal_server_error_path);
            then.status(500).body("Help! I'm in a nutshell!");
        });

        let client = ReqwestClient::new();
        let graphql_client = GraphQLClient::new(
            &server.url(internal_server_error_path),
            client,
            Duration::from_secs(3),
        );

        let response = graphql_client
            .execute(
                "{}".to_string(),
                &HeaderMap::new(),
                true,
                EndpointKind::ApolloStudio,
            )
            .await;

        let mock_hits = internal_server_error_mock.calls();

        assert!(mock_hits > 1);
        assert!(response.is_err());
    }

    #[tokio::test]
    async fn test_unrecoverable_client_error() {
        let server = MockServer::start();
        let not_found_path = "/austin-powers-the-musical";
        let not_found_mock = server.mock(|when, then| {
            when.method(POST).path(not_found_path);
            then.status(404).body("pretty sure that one never happened");
        });

        let client = ReqwestClient::new();
        let graphql_client =
            GraphQLClient::new(&server.url(not_found_path), client, Duration::from_secs(3));

        let response = graphql_client
            .execute(
                "{}".to_string(),
                &HeaderMap::new(),
                true,
                EndpointKind::ApolloStudio,
            )
            .await;

        let mock_hits = not_found_mock.calls();

        // A missing endpoint won't appear on a second attempt either.
        assert_eq!(mock_hits, 1);

        let error = response.expect_err("Response didn't error");
        assert!(error.to_string().contains("Not Found"));
    }

    // Only Platform API clients are given a trace ID. A request to anywhere else, like a customer's
    // own endpoint being introspected, must go out without trace headers.
    #[tokio::test]
    async fn a_client_with_no_trace_id_sends_no_trace_headers() {
        let server = MockServer::start();
        let path = "/anywhere-else";
        let mock = server.mock(|when, then| {
            when.method(POST)
                .path(path)
                .header_missing("traceparent")
                .header_missing("tracestate");
            then.status(200).body("{}");
        });
        let graphql_client = GraphQLClient::new(
            &server.url(path),
            ReqwestClient::new(),
            Duration::from_secs(3),
        );

        let response = graphql_client
            .execute(
                "{}".to_string(),
                &HeaderMap::new(),
                true,
                EndpointKind::Customer,
            )
            .await;

        assert!(response.is_ok(), "{response:?}");
        assert_eq!(mock.calls(), 1);
    }

    async fn execute_against_status(
        status: u16,
        endpoint_kind: EndpointKind,
    ) -> (usize, RoverClientError) {
        let server = MockServer::start();
        let path = "/who-does-number-two-work-for";
        let mock = server.mock(|when, then| {
            when.method(POST).path(path);
            then.status(status).body("no");
        });

        let graphql_client = GraphQLClient::new(
            &server.url(path),
            ReqwestClient::new(),
            Duration::from_secs(3),
        );
        let response = graphql_client
            .execute("{}".to_string(), &HeaderMap::new(), true, endpoint_kind)
            .await;

        (mock.calls(), response.expect_err("Response didn't error"))
    }

    #[tokio::test]
    async fn an_unauthorized_response_is_not_retried_and_blames_the_key() {
        let (calls, error) = execute_against_status(401, EndpointKind::ApolloStudio).await;

        assert_eq!(calls, 1);
        assert!(matches!(error, RoverClientError::InvalidKey));
    }

    // The status Studio uses today, per #1171.
    #[tokio::test]
    async fn a_not_acceptable_response_is_not_retried_and_blames_the_key() {
        let (calls, error) = execute_against_status(406, EndpointKind::ApolloStudio).await;

        assert_eq!(calls, 1);
        assert!(matches!(error, RoverClientError::InvalidKey));
    }

    #[tokio::test]
    async fn a_forbidden_response_is_not_retried_and_does_not_blame_the_key() {
        let (calls, error) = execute_against_status(403, EndpointKind::ApolloStudio).await;

        assert_eq!(calls, 1);
        assert!(matches!(error, RoverClientError::SendRequest { .. }));
    }

    #[tokio::test]
    async fn a_non_studio_endpoint_never_blames_the_api_key() {
        let (_, error) = execute_against_status(401, EndpointKind::Customer).await;

        assert!(matches!(error, RoverClientError::SendRequest { .. }));
    }

    #[tokio::test]
    async fn a_rate_limited_request_is_still_retried() {
        let (calls, _) = execute_against_status(429, EndpointKind::ApolloStudio).await;

        assert!(calls > 1);
    }

    #[tokio::test]
    async fn test_timeout_error() {
        let server = MockServer::start();
        let timeout_path = "/i-timeout-easily";
        let timeout_mock = server.mock(|when, then| {
            when.method(POST).path(timeout_path);
            then.status(200)
                .body("you've missed your bus")
                .delay(Duration::from_secs(3));
        });

        let client = reqwest::ClientBuilder::new()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let graphql_client =
            GraphQLClient::new(&server.url(timeout_path), client, Duration::from_secs(3));

        let response = graphql_client
            .execute(
                "{}".to_string(),
                &HeaderMap::new(),
                true,
                EndpointKind::ApolloStudio,
            )
            .await;

        let mock_hits = timeout_mock.calls();

        assert!(mock_hits > 1);
        assert!(response.is_err());

        let error = response.expect_err("Response didn't error");
        let reqwest_error = error.source().unwrap().source().unwrap();
        assert!(reqwest_error.to_string().contains("operation timed out"));
    }
}
