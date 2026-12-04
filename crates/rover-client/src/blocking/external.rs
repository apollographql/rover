//! Client pieces for an application-managed bearer token: reporting a credential rejection the
//! Platform API puts in a response body, and opt-in observation of the token an identity lookup
//! authenticated with.

use std::{
    sync::Arc,
    task::{Context, Poll},
};

use parking_lot::Mutex;
use rover_auth::{external_auth::ExternalAuthError, external_token::ExternalAccessToken};
use rover_graphql::CredentialRejection;
use rover_http::{HttpRequest, HttpResponse, HttpServiceError};
use rover_tower::ResponseFuture;
use serde::de::IgnoredAny;
use tower::{Layer, Service};

/// Reports a credential rejection in a GraphQL response body as [`ExternalAuthError::Rejected`].
///
/// The Platform API can refuse a credential with a `200` response whose GraphQL errors say so,
/// as [`CredentialRejection`] recognizes. Rover's GraphQL clients don't know the credential came
/// from an application, so classifying it here gives every external path the same error. Place
/// it above retry middleware: a refused credential must not be sent again.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BodyRejectionLayer;

impl<S> Layer<S> for BodyRejectionLayer {
    type Service = BodyRejection<S>;

    fn layer(&self, inner: S) -> Self::Service {
        BodyRejection { inner }
    }
}

/// Middleware built by [`BodyRejectionLayer`].
#[derive(Clone, Debug)]
pub(crate) struct BodyRejection<S> {
    inner: S,
}

impl<S> Service<HttpRequest> for BodyRejection<S>
where
    S: Service<HttpRequest, Response = HttpResponse, Error = HttpServiceError>,
    S::Future: Send + 'static,
{
    type Response = HttpResponse;
    type Error = HttpServiceError;
    type Future = ResponseFuture<Result<HttpResponse, HttpServiceError>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: HttpRequest) -> Self::Future {
        let response = self.inner.call(request);
        Box::pin(async move {
            let response = response.await?;
            let (parts, body) = response.into_parts();
            let Ok(body) = http_body_util::BodyExt::collect(body).await;
            let body = body.to_bytes();
            let rejected = parts.status.is_success()
                && serde_json::from_slice::<graphql_client::Response<IgnoredAny>>(&body)
                    .is_ok_and(|response| response.rejects_credential());
            if rejected {
                return Err(ExternalAuthError::Rejected.into());
            }
            Ok(HttpResponse::from_parts(
                parts,
                http_body_util::Full::new(body),
            ))
        })
    }
}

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
        let token = self.0.lock().take();
        result.is_ok().then_some(token).flatten()
    }

    pub(super) fn observe(&self, token: ExternalAccessToken) -> ExternalAccessToken {
        *self.0.lock() = Some(token.clone());
        token
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::Arc, task::Poll, time::Duration};

    use http::{Request, Response, StatusCode};
    use parking_lot::Mutex;
    use rover_auth::{
        external_auth::{
            external_auth_error, ExternalAuthError, ExternalAuthLayer, ExternalAuthPolicy,
        },
        external_token::{mock::MockTokenSourceService, ExternalAccessToken},
    };
    use rover_http::{retry::RetryPolicy, test::MockHttpService, Full, HttpService};
    use rover_studio::service::permission_denied::PermissionDeniedLayer;
    use rover_tower::test::MockCloneService;
    use rstest::rstest;
    use speculoos::prelude::*;
    use tower::{retry::RetryLayer, ServiceBuilder, ServiceExt};

    use super::ExternalTokenCapture;

    /// The external authentication stack a capturing client builds, over mocked dependencies.
    ///
    /// Mirrors the layer order of `StudioClient::external_service`; keep the two in step. The
    /// integration tests in `tests/external_auth.rs` exercise the real stack.
    fn capturing_service(
        source: MockTokenSourceService,
        http: MockHttpService,
        capture: &ExternalTokenCapture,
    ) -> HttpService {
        let observer = capture.clone();
        let source =
            MockCloneService::new(source).map_response(move |token| observer.observe(token));
        ServiceBuilder::new()
            .layer(PermissionDeniedLayer::with_error(
                ExternalAuthError::PermissionDenied,
            ))
            .layer(RetryLayer::new(ExternalAuthPolicy::with_transient_retries(
                RetryPolicy::new(Duration::from_secs(5)),
            )))
            .layer(ExternalAuthLayer::new(source))
            .service(MockCloneService::new(http))
            .boxed_clone()
    }

    /// A token source that always yields `token`.
    fn constant_source(token: &'static str) -> MockTokenSourceService {
        let mut source = MockTokenSourceService::new();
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
        let mut source = MockTokenSourceService::new();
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
                recorded.lock().push(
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
        assert_that!(sent.lock().clone()).is_equal_to(
            sent_tokens
                .iter()
                .map(|token| format!("Bearer {token}"))
                .collect::<Vec<_>>(),
        );
    }

    #[rstest]
    #[case::unchanged_rejection(401, ExternalAuthError::Rejected)]
    #[case::permission_denied(403, ExternalAuthError::PermissionDenied)]
    #[tokio::test(start_paused = true)]
    async fn a_failed_lookup_never_yields_the_captured_token(
        #[case] status: u16,
        #[case] expected: ExternalAuthError,
    ) {
        let mut http = MockHttpService::new();
        http.expect_poll_ready().returning(|_| Poll::Ready(Ok(())));
        http.expect_call().once().return_once(move |_| {
            futures::future::ready(Ok(Response::builder()
                .status(status)
                .body(Full::default())
                .unwrap()))
        });
        let capture = ExternalTokenCapture::default();
        let service = capturing_service(constant_source("A"), http, &capture);

        let result = service.oneshot(Request::new(Full::default())).await;

        assert_that!(result
            .as_ref()
            .map(|response| response.status())
            .map_err(|error| external_auth_error(error).cloned()))
        .is_equal_to(Err(Some(expected)));
        assert_that!(capture.take_for(&result)).is_none();
        assert_that!(capture.take_for(&Ok::<(), ()>(()))).is_none();
    }

    #[test]
    fn a_failure_after_the_response_still_clears_the_capture() {
        let capture = ExternalTokenCapture::default();
        capture.observe(ExternalAccessToken::parse(b"A").unwrap());

        assert_that!(capture.take_for(&Err::<(), _>("the response could not be decoded")))
            .is_none();
        assert_that!(capture.take_for(&Ok::<(), ()>(()))).is_none();
    }
}
