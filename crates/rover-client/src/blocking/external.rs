//! External-token response privacy and opt-in identity token capture.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use bytes::Bytes;
use rover_auth::external_token::ExternalAccessToken;
use rover_http::{BodyExt, Full, HttpRequest, HttpResponse, HttpServiceError};
use serde::Deserialize;
use tower::Service;

/// Opt-in, short-lived capture for deliberate identity credential unmasking.
///
/// Use a fresh capture for each identity lookup, and read it with [`Self::take_for`], which
/// yields the token only for a successful lookup. It observes the token source's reads and
/// never supplies credentials. It is accurate because external authentication sends each
/// token it reads, or fails, and never rereads the source after the server answers.
/// Clones share one slot; never share a capture between overlapping lookups.
#[derive(Clone, Default)]
pub struct ExternalTokenCapture(Arc<Mutex<Option<ExternalAccessToken>>>);

impl std::fmt::Debug for ExternalTokenCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExternalTokenCapture([REDACTED])")
    }
}

impl ExternalTokenCapture {
    /// Removes the last observed token if `result`, the lookup's outcome, is a success.
    ///
    /// Pass the final result the user sees, after any mapping that can still turn a
    /// response into an error.
    ///
    /// Observing a source read does not prove the server accepted the token, so a failed
    /// lookup only clears the capture. On success, the token is the one that authenticated
    /// the final attempt. Stored-credential services do not populate the capture.
    pub fn take_for<T, E>(&self, result: &Result<T, E>) -> Option<ExternalAccessToken> {
        let token = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        result.is_ok().then_some(token).flatten()
    }

    pub(super) fn observe(&self, token: ExternalAccessToken) -> ExternalAccessToken {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(token.clone());
        token
    }
}

/// Recognizes response errors without allocating or deserializing the response's data.
#[derive(Deserialize)]
struct Errors {
    errors: Option<Vec<graphql_client::Error>>,
}

/// Redacts an external token that the server reflected into a GraphQL error.
///
/// Wraps each authenticated attempt, which leaves the attempt's token on the response.
/// Successful response data is never rewritten.
#[derive(Clone)]
pub(super) struct RedactReflectedToken<S> {
    inner: S,
}

impl<S> RedactReflectedToken<S> {
    pub(super) const fn new(inner: S) -> Self {
        Self { inner }
    }

    fn redact(value: &mut serde_json::Value, token: &ExternalAccessToken) {
        match value {
            serde_json::Value::String(value) => {
                *value = value.replace(token.secret(), "[REDACTED]");
            }
            serde_json::Value::Array(values) => {
                values
                    .iter_mut()
                    .for_each(|value| Self::redact(value, token));
            }
            serde_json::Value::Object(values) => {
                *values = std::mem::take(values)
                    .into_iter()
                    .map(|(key, mut value)| {
                        Self::redact(&mut value, token);
                        // Keys that differ only by the token collapse into one, keeping the
                        // last value. Losing one is acceptable in an error diagnostic.
                        (key.replace(token.secret(), "[REDACTED]"), value)
                    })
                    .collect();
            }
            _ => {}
        }
    }

    /// `bytes` with `token` redacted from its GraphQL errors, or `None` when they don't
    /// reflect it.
    ///
    /// A body that doesn't match the GraphQL error shape passes through unredacted. That
    /// stays safe only because a later decode failure reports neither the body nor serde's
    /// message; keep those diagnostics body-free if this changes.
    fn redacted_body(
        bytes: &[u8],
        token: &ExternalAccessToken,
    ) -> Result<Option<Bytes>, serde_json::Error> {
        serde_json::from_slice::<Errors>(bytes)
            .ok()
            .and_then(|body| body.errors)
            .map(|errors| serde_json::to_string(&errors))
            .transpose()
            .map(|encoded| encoded.filter(|encoded| encoded.contains(token.secret())))
            .and_then(|reflected| {
                reflected
                    .map(|_| {
                        // Parse data only in the exceptional case of a reflected credential.
                        // serde_json's normal depth limit also bounds the redaction traversal.
                        serde_json::from_slice::<serde_json::Value>(bytes).and_then(|mut body| {
                            if let Some(errors) = body.get_mut("errors") {
                                Self::redact(errors, token);
                            }
                            serde_json::to_vec(&body).map(Bytes::from)
                        })
                    })
                    .transpose()
            })
    }
}

impl<S> Service<HttpRequest> for RedactReflectedToken<S>
where
    S: Service<HttpRequest, Response = HttpResponse, Error = HttpServiceError>,
    S::Future: Send + 'static,
{
    type Response = HttpResponse;
    type Error = HttpServiceError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, HttpServiceError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: HttpRequest) -> Self::Future {
        let future = self.inner.call(request);
        Box::pin(async move {
            let mut response = future.await?;
            let Ok(body) = response.body().clone().collect().await;
            let redacted = response
                .extensions_mut()
                .remove::<ExternalAccessToken>()
                .map(|token| Self::redacted_body(&body.to_bytes(), &token))
                .transpose()
                .map_err(|error| HttpServiceError::Unexpected(Box::new(error)))?
                .flatten();
            if let Some(bytes) = redacted {
                *response.body_mut() = Full::new(bytes);
                response.headers_mut().remove(http::header::CONTENT_LENGTH);
            }
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        task::Poll,
        time::Duration,
    };

    use bytes::Bytes;
    use http::{Request, Response, StatusCode};
    use rover_auth::{
        external_auth::{ExternalAuthError, ExternalAuthLayer, ExternalAuthOperationLayer},
        external_token::{ExternalAccessToken, ExternalTokenError},
    };
    use rover_graphql::{GraphQLRequest, GraphQLService, GraphQLServiceError};
    use rover_http::{
        retry::RetryPolicy, test::MockHttpService, Full, HttpService, HttpServiceError,
    };
    use rover_studio::service::{
        permission_denied::PermissionDeniedLayer, rejected_credential::RejectedCredentialLayer,
    };
    use rover_tower::{mock_service, test::MockCloneService};
    use rstest::rstest;
    use speculoos::prelude::*;
    use tower::{retry::RetryLayer, ServiceBuilder, ServiceExt};

    use super::ExternalTokenCapture;
    use crate::operations::config::who_am_i::{config_who_am_i_query, ConfigWhoAmIQuery};

    /// The token source's request; mockall needs a named type here.
    type TokenRequest = ();

    mock_service!(Token, TokenRequest, ExternalAccessToken, ExternalTokenError);

    /// The external authentication stack a capturing client builds, over mocked dependencies.
    fn capturing_service(
        source: MockTokenService,
        http: MockHttpService,
        capture: &ExternalTokenCapture,
    ) -> HttpService {
        let observer = capture.clone();
        let source =
            MockCloneService::new(source).map_response(move |token| observer.observe(token));
        ServiceBuilder::new()
            .layer(ExternalAuthOperationLayer)
            .layer(RejectedCredentialLayer::with_error(
                ExternalAuthError::Rejected,
            ))
            .layer(PermissionDeniedLayer::with_error(
                ExternalAuthError::PermissionDenied,
            ))
            .layer(RetryLayer::new(RetryPolicy::new(Duration::from_secs(5))))
            .layer(ExternalAuthLayer::new(source))
            .service(MockCloneService::new(http))
            .boxed_clone()
    }

    /// A token source that always yields `token`.
    fn constant_source(token: &'static str) -> MockTokenService {
        let mut source = MockTokenService::new();
        source
            .expect_poll_ready()
            .returning(|_| Poll::Ready(Ok(())));
        source.expect_call().returning(move |_| {
            futures::future::ready(Ok(ExternalAccessToken::parse(token.as_bytes()).unwrap()))
        });
        source
    }

    #[rstest]
    #[case::success(&[200], &["A"])]
    #[case::transient_retry(&[500, 200], &["A", "B"])]
    #[case::unauthorized(&[401, 200], &["A", "B"])]
    #[case::not_acceptable(&[406, 200], &["A", "B"])]
    #[tokio::test(start_paused = true)]
    async fn the_capture_keeps_the_token_of_the_final_attempt(
        #[case] statuses: &'static [u16],
        #[case] sent_tokens: &'static [&'static str],
    ) {
        // The source would yield another token if it were read again after the answer.
        let mut tokens = VecDeque::from(["A", "B", "C"]);
        let mut source = MockTokenService::new();
        source
            .expect_poll_ready()
            .returning(|_| Poll::Ready(Ok(())));
        source
            .expect_call()
            .times(sent_tokens.len())
            .returning(move |_| {
                futures::future::ready(Ok(ExternalAccessToken::parse(
                    tokens.pop_front().unwrap().as_bytes(),
                )
                .unwrap()))
            });
        let sent = Arc::new(Mutex::new(Vec::new()));
        let recorded = sent.clone();
        let mut responses = statuses.iter().copied().collect::<VecDeque<_>>();
        let mut http = MockHttpService::new();
        http.expect_poll_ready().returning(|_| Poll::Ready(Ok(())));
        http.expect_call()
            .times(statuses.len())
            .returning(move |request| {
                recorded.lock().unwrap().push(
                    request.headers()[http::header::AUTHORIZATION]
                        .to_str()
                        .unwrap()
                        .to_owned(),
                );
                futures::future::ready(Ok(Response::builder()
                    .status(responses.pop_front().unwrap())
                    .body(Full::default())
                    .unwrap()))
            });
        let capture = ExternalTokenCapture::default();
        let service = capturing_service(source, http, &capture);

        let result = service
            .oneshot(Request::new(Full::default()))
            .await
            .map(|response| response.status());

        assert_that!(result.as_ref().map_err(ToString::to_string))
            .is_ok()
            .is_equal_to(&StatusCode::OK);
        assert_that!(format!("{capture:?}"))
            .is_equal_to("ExternalTokenCapture([REDACTED])".to_string());
        assert_that!(capture
            .take_for(&result)
            .map(|token| token.secret().to_string()))
        .is_some()
        .is_equal_to(sent_tokens.last().unwrap().to_string());
        assert_that!(capture.take_for(&result)).is_none();
        assert_that!(sent.lock().unwrap().clone()).is_equal_to(
            sent_tokens
                .iter()
                .map(|token| format!("Bearer {token}"))
                .collect::<Vec<_>>(),
        );
    }

    #[rstest]
    #[case::unchanged_rejection(401, "", "Rejected")]
    #[case::permission_denied(403, "", "PermissionDenied")]
    #[case::graphql_error(
        200,
        r#"{"data": null, "errors": [{"message": "lookup failed"}]}"#,
        "No data field provided"
    )]
    #[tokio::test(start_paused = true)]
    async fn a_failed_lookup_never_yields_the_captured_token(
        #[case] status: u16,
        #[case] body: &'static str,
        #[case] expected_failure: &str,
    ) {
        let mut http = MockHttpService::new();
        http.expect_poll_ready().returning(|_| Poll::Ready(Ok(())));
        http.expect_call().once().return_once(move |_| {
            futures::future::ready(Ok(Response::builder()
                .status(status)
                .body(Full::new(Bytes::from_static(body.as_bytes())))
                .unwrap()))
        });
        let capture = ExternalTokenCapture::default();
        let service = GraphQLService::new(
            None,
            capturing_service(constant_source("A"), http, &capture),
        );

        let result = service
            .oneshot(GraphQLRequest::<ConfigWhoAmIQuery>::new(
                config_who_am_i_query::Variables {},
            ))
            .await;

        // A status failure is reported as the external authentication error behind it.
        let failure = match &result {
            Err(GraphQLServiceError::UpstreamService(source)) => source
                .downcast_ref::<HttpServiceError>()
                .and_then(|error| <&ExternalAuthError>::try_from(error).ok())
                .map(|error| format!("{error:?}")),
            Err(error) => Some(error.to_string()),
            Ok(_) => None,
        };
        assert_that!(failure)
            .is_some()
            .is_equal_to(expected_failure.to_string());
        assert_that!(capture.take_for(&result)).is_none();
        assert_that!(capture.take_for(&Ok::<(), ()>(()))).is_none();
    }
}
