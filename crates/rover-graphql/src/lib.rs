#![warn(missing_docs)]
#![cfg_attr(
    not(test),
    deny(
        clippy::exit,
        clippy::panic,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
    )
)]

//! Provides GraphQL Middleware for HTTP Services

use std::{convert::Infallible, fmt, future::Future, pin::Pin, str::FromStr};

use bytes::Bytes;
use graphql_client::GraphQLQuery;
use http::{uri::InvalidUri, HeaderValue, Method, StatusCode, Uri};
use http_body_util::Full;
use rover_http::{BodyExt, HttpRequest, HttpResponse};
use serde::{Deserialize, Serialize};
use tower::{Layer, Service};
use url::Url;

const JSON_CONTENT_TYPE: &str = "application/json";

#[derive(Serialize, Deserialize, Debug, Clone)]
struct PartialErrorInnerError {
    message: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct PartialErrorInnerErrorList {
    errors: Vec<PartialErrorInnerError>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct PartialErrorInnerBody {
    body: PartialErrorInnerErrorList,
}

#[derive(Debug, Clone)]
struct SimplifiedErrorList {
    errors: Vec<String>,
}

impl From<&Vec<graphql_client::Error>> for SimplifiedErrorList {
    fn from(errors: &Vec<graphql_client::Error>) -> Self {
        Self {
            errors: errors.iter().flat_map(ErrorMessages::messages).collect(),
        }
    }
}

/// Every message a GraphQL error carries.
trait ErrorMessages {
    fn messages(&self) -> impl Iterator<Item = String>;
}

impl ErrorMessages for graphql_client::Error {
    fn messages(&self) -> impl Iterator<Item = String> {
        // Some upstream services wrap a nested error body in `extensions.response` (e.g. a
        // federated subgraph's own error response); surface those messages too. But always
        // include the error's own top-level `message` first - that's where Studio's own
        // credential-rejection errors ("Unauthorized: Invalid credentials provided") actually
        // live, with no nested `response` extension at all.
        let nested = self
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get("response"))
            .map(ToString::to_string)
            .and_then(|response| serde_json::from_str::<PartialErrorInnerBody>(&response).ok())
            .map(|partial_error_inner_body| partial_error_inner_body.body.errors)
            .into_iter()
            .flatten()
            .map(|partial_error_inner_error| partial_error_inner_error.message);
        std::iter::once(self.message.clone()).chain(nested)
    }
}

/// The message Studio puts in a GraphQL error when it refuses a credential. The status is in the
/// message because it never was a status on the response: Studio answers `200`.
pub const REJECTED_CREDENTIAL_MESSAGE: &str = "406: Not Acceptable";

/// Recognizes a GraphQL response in which the Platform API rejected the credential.
///
/// The Platform API can refuse a credential with a `200` response whose GraphQL errors say so,
/// either as [`REJECTED_CREDENTIAL_MESSAGE`] or with a message mentioning "unauthorized" or
/// "invalid credentials", including in an error nested in `extensions.response`. An error that
/// says a valid credential is not permitted to do something (a `NOT_ALLOWED_BY_*` code, or
/// `REQUEST_UNAUTHORIZED`) also says "unauthorized" but is not a rejected credential. Only Studio
/// speaks this protocol: don't apply it to a customer's own GraphQL endpoint, which could return
/// the same messages for unrelated reasons.
pub trait CredentialRejection {
    /// Whether this says the credential was rejected.
    fn rejects_credential(&self) -> bool;
}

impl CredentialRejection for graphql_client::Error {
    fn rejects_credential(&self) -> bool {
        self.message == REJECTED_CREDENTIAL_MESSAGE
            || (!self.denies_permission()
                && self.messages().any(|message| {
                    let message = message.to_lowercase();
                    message.contains("unauthorized") || message.contains("invalid credentials")
                }))
    }
}

/// Error code Studio gives a request that is not allowed to do something with a valid credential.
const REQUEST_UNAUTHORIZED_CODE: &str = "REQUEST_UNAUTHORIZED";

/// Prefix of the codes Studio gives a valid credential that lacks a role, plan or membership.
const NOT_ALLOWED_CODE_PREFIX: &str = "NOT_ALLOWED_BY_";

/// Recognizes an error Studio gives a valid credential that is not permitted to do something.
trait PermissionDenial {
    /// Whether Studio says the credential is valid but not permitted to do this. These messages
    /// also say "Unauthorized", so they must not be taken as a rejected credential.
    fn denies_permission(&self) -> bool;
}

impl PermissionDenial for graphql_client::Error {
    fn denies_permission(&self) -> bool {
        let code = self
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get("code"))
            .and_then(serde_json::Value::as_str);
        // Some Studio errors carry their code only as a prefix of the message.
        code == Some(REQUEST_UNAUTHORIZED_CODE)
            || code.is_some_and(|code| code.starts_with(NOT_ALLOWED_CODE_PREFIX))
            || self
                .messages()
                .any(|message| message.starts_with(NOT_ALLOWED_CODE_PREFIX))
    }
}

impl CredentialRejection for [graphql_client::Error] {
    fn rejects_credential(&self) -> bool {
        self.iter().any(CredentialRejection::rejects_credential)
    }
}

impl<T> CredentialRejection for graphql_client::Response<T> {
    fn rejects_credential(&self) -> bool {
        self.errors
            .as_deref()
            .is_some_and(CredentialRejection::rejects_credential)
    }
}

/// Re-export / renamed type alias for [`graphql_client::Response`]
pub type GraphQLResponse<T> = graphql_client::Response<T>;

/// Errors that may occur from using a [`GraphQLService`]
#[derive(thiserror::Error, Debug)]
pub enum GraphQLServiceError<T: Send + Sync + fmt::Debug> {
    /// There was no data field provided in the response
    #[error("No data field provided")]
    NoData(Vec<graphql_client::Error>),
    /// The response returned some data, but there were errors
    #[error("Data was returned, but with errors: {}", friendly_errors_detail.join(" "))]
    PartialError {
        /// The partial data returned
        data: T,
        /// The GraphQL errors that were produced
        errors: Vec<graphql_client::Error>,
        /// display ready decoration of `errors`
        friendly_errors_detail: Vec<String>,
    },
    /// The request failed to present credentials that authorize for the current request.
    #[error(
        "Invalid credentials provided. See \"Authenticating with GraphOS\" [https://www.apollographql.com/docs/rover/configuring]."
    )]
    InvalidCredentials(),
    /// Data serialization error
    #[error("Serialization error")]
    Serialization(serde_json::Error),
    /// Data deserialization error
    ///
    /// The message names the HTTP status and where parsing failed, but deliberately never the
    /// body or `serde_json`'s own message: a body that failed to parse may still carry a secret
    /// (a client-credential pair's, from a create or rotate), and `serde_json`'s message can quote
    /// a string value from it.
    #[error(
        "Deserialization error: the response (HTTP {status_code}) had a {} error at line {}, column {}",
        describe_category(error.classify()),
        error.line(),
        error.column()
    )]
    Deserialization {
        /// The source error
        error: serde_json::Error,
        /// The data that was attempted to be deserialized
        data: Bytes,
        /// The [`StatusCode`] of the request
        status_code: StatusCode,
    },
    /// [`http`]-related error, probably from header-related tasks
    #[error("HTTP error")]
    Http(#[from] http::Error),
    /// Error that occurs from a failure to parse a [`Uri`] from a [`Url`]
    #[error("Unable to convert URL to URI.")]
    InvalidUri(#[from] InvalidUri),
    /// Errors that occur as a result of the underlying [`HttpService`] failing
    #[error("Upstream service error")]
    UpstreamService(#[from] Box<dyn std::error::Error + Send + Sync>),
    /// This shouldn't ever happen
    #[error(transparent)]
    Infallible(#[from] Infallible),
}

/// Wrapper around [`GraphQLQuery::Variables`]
/// This type requires something more concrete around it to be used appropriately
pub struct GraphQLRequest<Q: GraphQLQuery> {
    variables: Q::Variables,
}

impl<Q> fmt::Debug for GraphQLRequest<Q>
where
    Q: GraphQLQuery,
    Q::Variables: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        write!(f, "{:?}", self.variables)
    }
}

impl<Q> PartialEq for GraphQLRequest<Q>
where
    Q: GraphQLQuery,
    Q::Variables: PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        self.variables == other.variables
    }
}

impl<Q: GraphQLQuery> GraphQLRequest<Q> {
    /// Constructs a new [`GraphQLRequest`]
    pub const fn new(variables: Q::Variables) -> GraphQLRequest<Q> {
        GraphQLRequest { variables }
    }
    /// Consumes the [`GraphQLRequest`] and produces the inner [`GraphQLQuery::Variables`] object
    pub fn into_inner(self) -> Q::Variables {
        self.variables
    }
}

/// Where a [`GraphQLService`] sends its requests, and so whose errors it is reading.
#[derive(Clone, Debug)]
enum Destination {
    /// Apollo Studio. The inner service supplies the URI, and Studio's errors can reject the
    /// user's Apollo credential.
    Studio,
    /// A customer's own GraphQL endpoint. Its errors say nothing about the Apollo credential,
    /// even when the message looks like a rejection.
    Endpoint(Url),
}

/// [`Layer`] that wraps a service with GraphQL middleware
pub struct GraphQLLayer {
    destination: Destination,
}

impl GraphQLLayer {
    /// Constructs a [`GraphQLLayer`] for a customer's own GraphQL endpoint
    pub const fn new(endpoint: Url) -> GraphQLLayer {
        GraphQLLayer {
            destination: Destination::Endpoint(endpoint),
        }
    }

    /// Constructs a [`GraphQLLayer`] for Apollo Studio, whose URI the inner service supplies.
    /// Only a layer built this way treats a Studio credential-rejection message as
    /// [`GraphQLServiceError::InvalidCredentials`].
    pub const fn studio() -> GraphQLLayer {
        GraphQLLayer {
            destination: Destination::Studio,
        }
    }
}

impl<S> Layer<S> for GraphQLLayer {
    type Service = GraphQLService<S>;
    fn layer(&self, inner: S) -> Self::Service {
        GraphQLService {
            destination: self.destination.clone(),
            inner,
        }
    }
}

/// Middleware that wraps a service in GraphQL functionality
#[derive(Clone, Debug)]
pub struct GraphQLService<S> {
    inner: S,
    destination: Destination,
}

impl<S> GraphQLService<S> {
    /// Constructs a [`GraphQLService`] for a customer's own GraphQL endpoint
    pub const fn new(endpoint: Url, inner: S) -> GraphQLService<S> {
        GraphQLService {
            destination: Destination::Endpoint(endpoint),
            inner,
        }
    }

    /// Constructs a [`GraphQLService`] for Apollo Studio, whose URI the inner service supplies.
    /// Only a service built this way treats a Studio credential-rejection message as
    /// [`GraphQLServiceError::InvalidCredentials`].
    pub const fn studio(inner: S) -> GraphQLService<S> {
        GraphQLService {
            destination: Destination::Studio,
            inner,
        }
    }
}

impl<Q, S> Service<GraphQLRequest<Q>> for GraphQLService<S>
where
    Q: GraphQLQuery + Send + Sync + 'static,
    Q::Variables: Send,
    Q::ResponseData: Send + Sync + fmt::Debug,
    S: Service<HttpRequest, Response = HttpResponse> + Clone + Send + 'static,
    S::Future: Send,
    S::Error: std::error::Error + Send + Sync,
{
    type Response = Q::ResponseData;
    type Error = GraphQLServiceError<Q::ResponseData>;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        Service::poll_ready(&mut self.inner, cx)
            .map_err(|err| GraphQLServiceError::UpstreamService(Box::new(err)))
    }

    fn call(&mut self, req: GraphQLRequest<Q>) -> Self::Future {
        // https://docs.rs/tower/latest/tower/trait.Service.html#be-careful-when-cloning-inner-services
        let cloned = self.inner.clone();
        let mut client = std::mem::replace(&mut self.inner, cloned);

        // Only Studio's errors can reject a credential; a customer's endpoint could return the
        // same messages for other reasons.
        let (url, studio) = match &self.destination {
            Destination::Studio => (None, true),
            Destination::Endpoint(url) => (Some(url.clone()), false),
        };

        let fut = async move {
            let body = Q::build_query(req.into_inner());
            let body_bytes =
                Bytes::from(serde_json::to_vec(&body).map_err(GraphQLServiceError::Serialization)?);
            let req = http::Request::builder();
            let req = if let Some(url) = url.as_ref() {
                req.uri(Uri::from_str(url.as_ref())?)
            } else {
                req
            };
            let req = req
                .method(Method::POST)
                .header(
                    http::header::CONTENT_TYPE,
                    HeaderValue::from_static(JSON_CONTENT_TYPE),
                )
                .body(Full::new(body_bytes))
                .map_err(GraphQLServiceError::Http)?;
            let resp = client
                .call(req)
                .await
                .map_err(|err| GraphQLServiceError::UpstreamService(Box::new(err)))?;
            let status_code = resp.status();
            let body = resp.into_body().collect().await?.to_bytes();
            let graphql_response: graphql_client::Response<Q::ResponseData> =
                serde_json::from_slice(&body[..]).map_err(|err| {
                    GraphQLServiceError::Deserialization {
                        error: err,
                        data: body.clone(),
                        status_code,
                    }
                })?;

            if let Some(errors) = graphql_response.errors {
                // Checked once, regardless of whether the response also carried a
                // `data` field - a credential rejection is a credential rejection
                // whether or not the server happened to include `"data": null` or
                // omit the field entirely.
                if studio && errors.rejects_credential() {
                    return Err(GraphQLServiceError::InvalidCredentials {});
                }
                let friendly_errors_detail = SimplifiedErrorList::from(&errors).errors;

                match graphql_response.data {
                    Some(data) => Err(GraphQLServiceError::PartialError {
                        data,
                        errors,
                        friendly_errors_detail,
                    }),
                    None => Err(GraphQLServiceError::NoData(errors)),
                }
            } else {
                graphql_response
                    .data
                    .ok_or_else(|| GraphQLServiceError::NoData(Vec::default()))
            }
        };
        Box::pin(fut)
    }
}

//noinspection HttpUrlsUsage
/// Names a [`serde_json::error::Category`] for [`GraphQLServiceError::Deserialization`]'s
/// message: `syntax` means the body wasn't JSON at all, `data` that it was JSON of the wrong
/// shape.
const fn describe_category(category: serde_json::error::Category) -> &'static str {
    match category {
        serde_json::error::Category::Io => "I/O",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Eof => "unexpected end-of-input",
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use anyhow::Result;
    use bytes::Bytes;
    use futures::future;
    use graphql_client::{GraphQLQuery, QueryBody};
    use http::{HeaderValue, Method, StatusCode, Uri};
    use rover_http::{
        body::body_to_bytes, test::MockHttpService, Full, HttpRequest, HttpResponse,
        HttpServiceError,
    };
    use rover_tower::test::{expect_poll_ready, MockCloneService};
    use rstest::rstest;
    use serde::{Deserialize, Serialize};
    use serde_json::json;
    use speculoos::prelude::*;
    use tokio::task;
    use tower::{Service, ServiceBuilder, ServiceExt};
    use tower_test::mock;
    use url::Url;

    use super::{
        CredentialRejection, GraphQLLayer, GraphQLRequest, GraphQLService, GraphQLServiceError,
        JSON_CONTENT_TYPE,
    };

    struct TestQuery {}

    #[derive(Serialize)]
    struct TestQueryVariables {
        variable: i32,
    }

    #[derive(Serialize, Deserialize, Debug, Eq, PartialEq)]
    struct TestQueryResponse {
        inner_data: i32,
    }

    impl GraphQLQuery for TestQuery {
        type Variables = TestQueryVariables;
        type ResponseData = TestQueryResponse;

        fn build_query(variables: Self::Variables) -> QueryBody<Self::Variables> {
            QueryBody {
                variables,
                query: "query AskAQuestion { __typename }",
                operation_name: "AskAQuestion",
            }
        }
    }

    #[tokio::test]
    pub async fn test_successful_request() {
        let endpoint = Url::parse("http://example.com/graphql").unwrap();
        let (mock_service, mut handle) = mock::spawn::<HttpRequest, HttpResponse>();
        let mut service = ServiceBuilder::new()
            .layer(GraphQLLayer::new(endpoint.clone()))
            .map_err(HttpServiceError::Unexpected)
            .service(mock_service.into_inner());
        let service = ServiceExt::<GraphQLRequest<TestQuery>>::ready(&mut service)
            .await
            .unwrap();

        let variables = TestQueryVariables { variable: 7 };
        let request: GraphQLRequest<TestQuery> = GraphQLRequest::new(variables);
        let service_call_fut = service.call(request);

        task::spawn(async move {
            let (mut actual, send_response) = handle.next_request().await.unwrap();

            // Ensures that the request looks like we want it to
            assert_that!(actual.uri()).is_equal_to(&Uri::from_str(endpoint.as_str()).unwrap());
            assert_that!(actual.method()).is_equal_to(&Method::POST);
            assert_that!(actual.headers().get(http::header::CONTENT_TYPE).unwrap())
                .is_equal_to(&HeaderValue::from_static(JSON_CONTENT_TYPE));

            // Flattens out the bodies to bytes, as `Full<Bytes>` can't be evaluated
            let request_body = body_to_bytes(actual.body_mut()).await.unwrap();
            let expected_query_body = TestQuery::build_query(TestQueryVariables { variable: 7 });
            let expected_json_query_body =
                Bytes::from(serde_json::to_vec(&expected_query_body).unwrap());
            assert_that!(request_body).is_equal_to(expected_json_query_body);

            let graphql_response = graphql_client::Response {
                data: Some(TestQueryResponse { inner_data: 14 }),
                errors: None,
                extensions: None,
            };
            let mock_http_response = http::Response::builder()
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&graphql_response).unwrap(),
                )))
                .unwrap();
            send_response.send_response(mock_http_response);
        });

        let result = service_call_fut.await;

        assert_that!(result)
            .is_ok()
            .is_equal_to(TestQueryResponse { inner_data: 14 });
    }

    #[tokio::test]
    pub async fn test_error_no_data() -> Result<()> {
        let endpoint = Url::parse("http://example.com/graphql")?;
        let (mock_service, mut handle) = mock::spawn::<HttpRequest, HttpResponse>();
        let mut service = ServiceBuilder::new()
            .layer(GraphQLLayer::new(endpoint.clone()))
            .map_err(HttpServiceError::Unexpected)
            .service(mock_service.into_inner());
        let service = ServiceExt::<GraphQLRequest<TestQuery>>::ready(&mut service).await?;

        let variables = TestQueryVariables { variable: 7 };
        let request: GraphQLRequest<TestQuery> = GraphQLRequest::new(variables);
        let service_call_fut = service.call(request);

        // Background task that asserts conditions about the request to the mock service
        // and returns a mocked response
        task::spawn(async move {
            let (mut actual, send_response) = handle.next_request().await.unwrap();

            // Ensures that the request looks like we want it to
            assert_that!(actual.uri()).is_equal_to(&Uri::from_str(endpoint.as_str()).unwrap());
            assert_that!(actual.method()).is_equal_to(&Method::POST);
            assert_that!(actual.headers().get(http::header::CONTENT_TYPE).unwrap())
                .is_equal_to(&HeaderValue::from_static(JSON_CONTENT_TYPE));

            // Flattens out the bodies to bytes, as `Full<Bytes>` can't be evaluated
            let request_body = body_to_bytes(actual.body_mut()).await.unwrap();
            let expected_query_body = TestQuery::build_query(TestQueryVariables { variable: 7 });
            let expected_json_query_body =
                Bytes::from(serde_json::to_vec(&expected_query_body).unwrap());
            assert_that!(request_body).is_equal_to(expected_json_query_body);

            let error = graphql_client::Error {
                message: "something went wrong".to_string(),
                locations: None,
                path: None,
                extensions: None,
            };

            let graphql_response: graphql_client::Response<TestQueryResponse> =
                graphql_client::Response {
                    data: None,
                    errors: Some(vec![error]),
                    extensions: None,
                };
            let mock_http_response = http::Response::builder()
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&graphql_response).unwrap(),
                )))
                .unwrap();
            send_response.send_response(mock_http_response);
        });

        let result = service_call_fut.await;

        assert_that!(result).is_err().matches(|err| match err {
            GraphQLServiceError::NoData(errors) => {
                errors
                    == &vec![graphql_client::Error {
                        message: "something went wrong".to_string(),
                        locations: None,
                        path: None,
                        extensions: None,
                    }]
            }
            _ => false,
        });
        Ok(())
    }

    // Studio's own credential-rejection response has `"data": null` and puts
    // the credential-rejection message directly on the error, not nested
    // under `extensions.response`. The check must catch it whether the
    // message mentions "unauthorized", "invalid credentials", both, or
    // either in a different case.
    #[rstest]
    #[case::unauthorized_only("Unauthorized")]
    #[case::invalid_credentials_only("Invalid credentials provided")]
    #[case::both("Unauthorized: Invalid credentials provided")]
    #[case::mixed_case("UNAUTHORIZED: INVALID CREDENTIALS PROVIDED")]
    #[case::studio_status_message("406: Not Acceptable")]
    #[tokio::test]
    pub async fn test_invalid_credentials_with_null_data(#[case] message: &str) -> Result<()> {
        let message = message.to_string();
        let mut mock = MockHttpService::new();
        expect_poll_ready!(mock);
        mock.expect_call().returning(move |_| {
            let error = graphql_client::Error {
                message: message.clone(),
                locations: None,
                path: None,
                extensions: None,
            };
            let graphql_response: graphql_client::Response<TestQueryResponse> =
                graphql_client::Response {
                    data: None,
                    errors: Some(vec![error]),
                    extensions: None,
                };
            let mock_http_response = http::Response::builder()
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&graphql_response).unwrap(),
                )))
                .unwrap();
            future::ready(Ok(mock_http_response))
        });

        let service = GraphQLService::studio(MockCloneService::new(mock));
        let request: GraphQLRequest<TestQuery> =
            GraphQLRequest::new(TestQueryVariables { variable: 7 });
        let result = service.oneshot(request).await;

        assert_that!(result)
            .is_err()
            .matches(|err| matches!(err, GraphQLServiceError::InvalidCredentials()));
        Ok(())
    }

    // A customer's own endpoint can say "unauthorized" about its own auth. That's the
    // endpoint's error, not a rejection of the user's Apollo credential.
    #[rstest]
    #[case::unauthorized("Unauthorized")]
    #[case::studio_status_message("406: Not Acceptable")]
    #[tokio::test]
    pub async fn test_a_customer_endpoint_never_rejects_the_apollo_credential(
        #[case] message: &str,
    ) -> Result<()> {
        let message = message.to_string();
        let error = graphql_client::Error {
            message: message.clone(),
            locations: None,
            path: None,
            extensions: None,
        };
        let body = serde_json::to_vec(&graphql_client::Response::<TestQueryResponse> {
            data: None,
            errors: Some(vec![error.clone()]),
            extensions: None,
        })?;
        let mut mock = MockHttpService::new();
        expect_poll_ready!(mock);
        mock.expect_call().returning(move |_| {
            future::ready(Ok(http::Response::builder()
                .body(Full::new(Bytes::from(body.clone())))
                .unwrap()))
        });

        let service = GraphQLService::new(
            Url::parse("http://example.com/graphql")?,
            MockCloneService::new(mock),
        );
        let request: GraphQLRequest<TestQuery> =
            GraphQLRequest::new(TestQueryVariables { variable: 7 });
        let result = service.oneshot(request).await;

        let errors = match result {
            Err(GraphQLServiceError::NoData(errors)) => Some(errors),
            _ => None,
        };
        assert_that!(errors).is_equal_to(Some(vec![error]));
        Ok(())
    }

    // Even with partial `data`, a customer's own endpoint saying "unauthorized" is reported as
    // the endpoint's own partial error, never as a rejection of the Apollo credential.
    #[rstest]
    #[case::unauthorized("Unauthorized")]
    #[case::studio_status_message("406: Not Acceptable")]
    #[tokio::test]
    pub async fn test_a_customer_endpoint_never_rejects_the_apollo_credential_with_partial_data(
        #[case] message: &str,
    ) -> Result<()> {
        let error = graphql_client::Error {
            message: message.to_string(),
            locations: None,
            path: None,
            extensions: None,
        };
        let body = serde_json::to_vec(&graphql_client::Response::<TestQueryResponse> {
            data: Some(TestQueryResponse { inner_data: 0 }),
            errors: Some(vec![error.clone()]),
            extensions: None,
        })?;
        let mut mock = MockHttpService::new();
        expect_poll_ready!(mock);
        mock.expect_call().returning(move |_| {
            future::ready(Ok(http::Response::builder()
                .body(Full::new(Bytes::from(body.clone())))
                .unwrap()))
        });

        let service = GraphQLService::new(
            Url::parse("http://example.com/graphql")?,
            MockCloneService::new(mock),
        );
        let request: GraphQLRequest<TestQuery> =
            GraphQLRequest::new(TestQueryVariables { variable: 7 });
        let result = service.oneshot(request).await;

        let partial = match result {
            Err(GraphQLServiceError::PartialError {
                data,
                errors,
                friendly_errors_detail,
            }) => Some((data, errors, friendly_errors_detail)),
            _ => None,
        };
        assert_that!(partial).is_equal_to(Some((
            TestQueryResponse { inner_data: 0 },
            vec![error],
            vec![message.to_string()],
        )));
        Ok(())
    }

    // Same credential-rejection messages, but the response also carries a
    // (partial) `data` field - confirms the check isn't skipped just because
    // `data` happened to be present.
    #[rstest]
    #[case::unauthorized_only("Unauthorized")]
    #[case::invalid_credentials_only("Invalid credentials provided")]
    #[case::both("Unauthorized: Invalid credentials provided")]
    #[case::mixed_case("UNAUTHORIZED: INVALID CREDENTIALS PROVIDED")]
    #[case::studio_status_message("406: Not Acceptable")]
    #[tokio::test]
    pub async fn test_invalid_credentials_with_partial_data(#[case] message: &str) -> Result<()> {
        let message = message.to_string();
        let mut mock = MockHttpService::new();
        expect_poll_ready!(mock);
        mock.expect_call().returning(move |_| {
            let error = graphql_client::Error {
                message: message.clone(),
                locations: None,
                path: None,
                extensions: None,
            };
            let graphql_response: graphql_client::Response<TestQueryResponse> =
                graphql_client::Response {
                    data: Some(TestQueryResponse { inner_data: 0 }),
                    errors: Some(vec![error]),
                    extensions: None,
                };
            let mock_http_response = http::Response::builder()
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&graphql_response).unwrap(),
                )))
                .unwrap();
            future::ready(Ok(mock_http_response))
        });

        let service = GraphQLService::studio(MockCloneService::new(mock));
        let request: GraphQLRequest<TestQuery> =
            GraphQLRequest::new(TestQueryVariables { variable: 7 });
        let result = service.oneshot(request).await;

        assert_that!(result)
            .is_err()
            .matches(|err| matches!(err, GraphQLServiceError::InvalidCredentials()));
        Ok(())
    }

    // Studio says "Unauthorized" when a valid credential lacks a role, plan or membership. That
    // is the user's permission problem, not a rejected credential.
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
    #[tokio::test]
    pub async fn test_a_permission_denial_is_not_a_rejected_credential(
        #[case] message: &str,
        #[case] extensions: Option<serde_json::Value>,
    ) -> Result<()> {
        let error = graphql_client::Error {
            message: message.to_string(),
            locations: None,
            path: None,
            extensions: extensions.map(|value| serde_json::from_value(value).unwrap()),
        };
        let body = serde_json::to_vec(&graphql_client::Response::<TestQueryResponse> {
            data: None,
            errors: Some(vec![error.clone()]),
            extensions: None,
        })?;
        let mut mock = MockHttpService::new();
        expect_poll_ready!(mock);
        mock.expect_call().returning(move |_| {
            future::ready(Ok(http::Response::builder()
                .body(Full::new(Bytes::from(body.clone())))
                .unwrap()))
        });

        let service = GraphQLService::studio(MockCloneService::new(mock));
        let request: GraphQLRequest<TestQuery> =
            GraphQLRequest::new(TestQueryVariables { variable: 7 });
        let result = service.oneshot(request).await;

        let errors = match result {
            Err(GraphQLServiceError::NoData(errors)) => Some(errors),
            _ => None,
        };
        assert_that!(errors).is_equal_to(Some(vec![error]));
        Ok(())
    }

    // A non-credential error with `data` present must still fall through to
    // `PartialError`, not `InvalidCredentials` - the broadened substring
    // check must not swallow unrelated errors.
    #[tokio::test]
    pub async fn test_partial_error_when_not_a_credential_rejection() -> Result<()> {
        let mut mock = MockHttpService::new();
        expect_poll_ready!(mock);
        mock.expect_call().returning(|_| {
            let error = graphql_client::Error {
                message: "something went wrong".to_string(),
                locations: None,
                path: None,
                extensions: None,
            };
            let graphql_response: graphql_client::Response<TestQueryResponse> =
                graphql_client::Response {
                    data: Some(TestQueryResponse { inner_data: 0 }),
                    errors: Some(vec![error]),
                    extensions: None,
                };
            let mock_http_response = http::Response::builder()
                .body(Full::new(Bytes::from(
                    serde_json::to_vec(&graphql_response).unwrap(),
                )))
                .unwrap();
            future::ready(Ok(mock_http_response))
        });

        let service = GraphQLService::studio(MockCloneService::new(mock));
        let request: GraphQLRequest<TestQuery> =
            GraphQLRequest::new(TestQueryVariables { variable: 7 });
        let result = service.oneshot(request).await;

        assert_that!(result)
            .is_err()
            .matches(|err| matches!(err, GraphQLServiceError::PartialError { .. }));
        Ok(())
    }

    #[rstest]
    #[case::ok(StatusCode::OK)]
    #[case::internal_server_error(StatusCode::INTERNAL_SERVER_ERROR)]
    #[tokio::test]
    pub async fn test_json_deserialization_error(#[case] expected_status_code: StatusCode) {
        let endpoint = Url::parse("http://example.com/graphql").unwrap();
        let (mock_service, mut handle) = mock::spawn::<HttpRequest, HttpResponse>();
        let mut service = ServiceBuilder::new()
            .layer(GraphQLLayer::new(endpoint.clone()))
            .map_err(HttpServiceError::Unexpected)
            .service(mock_service.into_inner());
        let service = ServiceExt::<GraphQLRequest<TestQuery>>::ready(&mut service)
            .await
            .unwrap();

        let variables = TestQueryVariables { variable: 7 };
        let request: GraphQLRequest<TestQuery> = GraphQLRequest::new(variables);
        let service_call_fut = service.call(request);

        task::spawn(async move {
            let (mut actual, send_response) = handle.next_request().await.unwrap();

            // Ensures that the request looks like we want it to
            assert_that!(actual.uri()).is_equal_to(&Uri::from_str(endpoint.as_str()).unwrap());
            assert_that!(actual.method()).is_equal_to(&Method::POST);
            assert_that!(actual.headers().get(http::header::CONTENT_TYPE).unwrap())
                .is_equal_to(&HeaderValue::from_static(JSON_CONTENT_TYPE));

            // Flattens out the bodies to bytes, as `Full<Bytes>` can't be evaluated
            let request_body = body_to_bytes(actual.body_mut()).await.unwrap();
            let expected_query_body = TestQuery::build_query(TestQueryVariables { variable: 7 });
            let expected_json_query_body =
                Bytes::from(serde_json::to_vec(&expected_query_body).unwrap());
            assert_that!(request_body).is_equal_to(expected_json_query_body);

            let response = "something went wrong";
            let mock_http_response = http::Response::builder()
                .status(expected_status_code)
                .body(Full::new(Bytes::from(response.as_bytes())))
                .unwrap();
            send_response.send_response(mock_http_response);
        });

        let result = service_call_fut.await;

        let err = result.unwrap_err();
        assert_that!(err).matches(|err| match err {
            GraphQLServiceError::Deserialization {
                data, status_code, ..
            } => {
                status_code == &expected_status_code
                    && data == &Bytes::from("something went wrong".as_bytes())
            }
            _ => false,
        });
        // The message locates the failure without quoting the body, which may hold a secret.
        assert_that!(err.to_string()).is_equal_to(format!(
            "Deserialization error: the response (HTTP {expected_status_code}) had a syntax error \
            at line 1, column 1"
        ));
    }

    // A body of the right JSON syntax but the wrong shape is a `data` error, located precisely.
    #[test]
    fn a_mistyped_body_is_reported_as_a_data_error() {
        let error = serde_json::from_str::<()>("true").unwrap_err();
        let err = GraphQLServiceError::<()>::Deserialization {
            error,
            data: Bytes::from_static(b"true"),
            status_code: StatusCode::OK,
        };

        assert_that!(err.to_string()).is_equal_to(
            "Deserialization error: the response (HTTP 200 OK) had a data error at line 1, \
            column 4"
                .to_string(),
        );
    }

    #[test]
    fn http_message_excludes_its_cause() {
        let invalid_uri = "".parse::<http::Uri>().unwrap_err();
        let cause = invalid_uri.to_string();
        let err = GraphQLServiceError::<()>::Http(invalid_uri.into());

        assert_that!(err.to_string()).is_equal_to("HTTP error".to_string());
        assert_that!(std::error::Error::source(&err)
            .expect("cause is still linked")
            .to_string())
        .is_equal_to(cause);
    }

    #[test]
    fn upstream_service_message_excludes_its_cause() {
        let err = GraphQLServiceError::<()>::UpstreamService(Box::<
            dyn std::error::Error + Send + Sync,
        >::from(
            "the upstream service refused the request",
        ));

        assert_that!(err.to_string()).is_equal_to("Upstream service error".to_string());
        assert_that!(std::error::Error::source(&err)
            .expect("cause is still linked")
            .to_string())
        .is_equal_to("the upstream service refused the request".to_string());
    }

    #[rstest]
    #[case::studio_status_message(json!({"errors": [{"message": "406: Not Acceptable"}]}), true)]
    #[case::unauthorized(
        json!({"errors": [{"message": "Unauthorized: Invalid credentials provided"}]}),
        true
    )]
    #[case::invalid_credentials_any_case(json!({"errors": [{"message": "INVALID CREDENTIALS"}]}), true)]
    #[case::nested(
        json!({"errors": [{
            "message": "upstream failed",
            "extensions": {"response": {"body": {"errors": [{"message": "Unauthorized"}]}}}
        }]}),
        true
    )]
    #[case::one_of_several(
        json!({"errors": [{"message": "lookup failed"}, {"message": "406: Not Acceptable"}]}),
        true
    )]
    #[case::unrelated(json!({"errors": [{"message": "lookup failed"}]}), false)]
    #[case::status_in_other_text(json!({"errors": [{"message": "status 406 was not acceptable"}]}), false)]
    #[case::no_errors(json!({"data": {"me": null}}), false)]
    fn a_response_rejects_the_credential_only_when_an_error_says_so(
        #[case] body: serde_json::Value,
        #[case] expected: bool,
    ) {
        let response: graphql_client::Response<serde_json::Value> =
            serde_json::from_value(body).unwrap();

        assert_that!(response.rejects_credential()).is_equal_to(expected);
    }
}
