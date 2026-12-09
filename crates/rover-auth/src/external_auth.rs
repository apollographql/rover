//! Authentication with a bearer token that another application owns.
//!
//! Compose the two pieces around the per-attempt timeout:
//!
//! ```text
//! RetryLayer::new(ExternalAuthPolicy::...)  // one policy per operation
//!   -> ExternalAuthLayer::new(source)        // reads the token for each attempt
//!   -> TimeoutLayer -> transport
//! ```
//!
//! [`ExternalAuthLayer`] reads the token source once per attempt, outside the network timeout,
//! and sends whatever it read. It authorizes every request that passes through it, so add it
//! only to a service whose requests all go to the intended API.
//!
//! [`ExternalAuthPolicy`] resends an operation once, with a freshly read token, after the server
//! rejects the credential. Tower clones the policy for each call, so that allowance belongs to a
//! single operation. The resend happens immediately and never waits for a replacement, so the
//! supplying application must keep the file current rather than renew the token only after Rover
//! reports a failure. A rejection the resend cannot address ends the operation as
//! [`ExternalAuthError::Rejected`]. Every other failure is retried, or not, by the shared
//! [`RetryPolicy`] rules; report a permission status above the retry layer.
//!
//! The HTTP transport must not follow redirects: a redirect is not another Platform API attempt.

use std::task::{Context, Poll};

use futures::future::{Either, Ready, ready};
use http::{HeaderValue, StatusCode, header::AUTHORIZATION};
use rover_http::{
    HttpRequest, HttpResponse, HttpServiceError,
    retry::{RetryCount, RetryPolicy},
};
use rover_tower::{ResponseFuture, service::replace_ready_service};
use tower::{Layer, Service, ServiceExt, retry::Policy};

use crate::external_token::{ExternalAccessToken, ExternalTokenError};

/// Terminal external-authentication failures, distinct from transient transport failures.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExternalAuthError {
    /// The supplying application has not published a usable token.
    #[error(transparent)]
    Source(#[from] ExternalTokenError),
    /// Authentication failed, including an unchanged token after a status rejection.
    #[error(
        "The application-supplied credential was rejected. Renew it in the supplying application, then try again."
    )]
    Rejected,
    /// The authenticated account is not allowed to perform the operation.
    #[error("The application-supplied credential does not have permission for this operation.")]
    PermissionDenied,
}

impl From<ExternalAuthError> for HttpServiceError {
    /// Carries a terminal failure through an HTTP service without making it retryable.
    fn from(error: ExternalAuthError) -> Self {
        Self::Unexpected(Box::new(error))
    }
}

/// Recovers an external-authentication failure carried through a boxed HTTP service, if `err`
/// is one.
pub fn external_auth_error(err: &HttpServiceError) -> Option<&ExternalAuthError> {
    match err {
        HttpServiceError::Unexpected(source) => source.downcast_ref(),
        _ => None,
    }
}

/// The token an attempt was sent with, attached to its response for [`ExternalAuthPolicy`].
#[derive(Clone)]
struct SentToken(ExternalAccessToken);

/// A token the server has already rejected during this operation, which must not be resent.
#[derive(Clone)]
struct RejectedToken(ExternalAccessToken);

/// Retry policy for one operation authenticated by [`ExternalAuthLayer`].
///
/// After a 401 or 406 response it resends the request once, provided the source then yields a
/// different token. A rejection after that resend ends the operation as
/// [`ExternalAuthError::Rejected`]. It delegates every other outcome to the shared
/// [`RetryPolicy`], when one is given. Either way it raises the request's [`RetryCount`], so the
/// resend is counted like any other retry.
#[derive(Clone, Debug)]
pub struct ExternalAuthPolicy {
    transient: Option<RetryPolicy>,
    resent: bool,
}

impl ExternalAuthPolicy {
    /// Resends once after a rejection, and retries transient failures by `transient`'s rules.
    pub const fn with_transient_retries(transient: RetryPolicy) -> Self {
        Self {
            transient: Some(transient),
            resent: false,
        }
    }

    /// Resends once after a rejection and retries nothing else, for non-idempotent operations.
    ///
    /// A rejected request was refused before it took effect, so resending it is still safe.
    pub const fn without_transient_retries() -> Self {
        Self {
            transient: None,
            resent: false,
        }
    }
}

impl Policy<HttpRequest, HttpResponse, HttpServiceError> for ExternalAuthPolicy {
    type Future = Either<Ready<()>, tokio::time::Sleep>;

    fn retry(
        &mut self,
        request: &mut HttpRequest,
        result: &mut Result<HttpResponse, HttpServiceError>,
    ) -> Option<Self::Future> {
        if let Ok(response) = result
            && matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::NOT_ACCEPTABLE
            )
        {
            // Without the sent token there is nothing to compare a replacement against, which only
            // happens when `ExternalAuthLayer` is missing below this policy.
            let sent = response.extensions().get::<SentToken>().cloned();
            let Some(SentToken(token)) = sent.filter(|_| !self.resent) else {
                *result = Err(ExternalAuthError::Rejected.into());
                return None;
            };
            self.resent = true;
            request.extensions_mut().insert(RejectedToken(token));
            let RetryCount(retries) = RetryCount::of(request);
            request
                .extensions_mut()
                .insert(RetryCount(retries.saturating_add(1)));
            return Some(Either::Left(ready(())));
        }
        self.transient
            .as_mut()?
            .retry(request, result)
            .map(Either::Right)
    }

    fn clone_request(&mut self, request: &HttpRequest) -> Option<HttpRequest> {
        Some(request.clone())
    }
}

/// Authorizes each attempt with a token read from `source` immediately before it is sent.
///
/// The token source is a service so tests and other callers need not use a filesystem.
/// Neither constructing the layer nor waiting for readiness reads the source.
#[derive(Clone, Debug)]
pub struct ExternalAuthLayer<T> {
    source: T,
}

impl<T> ExternalAuthLayer<T> {
    /// Constructs a layer that authorizes requests with tokens from `source`.
    pub const fn new(source: T) -> Self {
        Self { source }
    }
}

impl<S, T: Clone> Layer<S> for ExternalAuthLayer<T> {
    type Service = ExternalAuth<S, T>;

    fn layer(&self, inner: S) -> Self::Service {
        ExternalAuth {
            inner,
            source: self.source.clone(),
        }
    }
}

/// Middleware built by [`ExternalAuthLayer`].
#[derive(Clone, Debug)]
pub struct ExternalAuth<S, T> {
    inner: S,
    source: T,
}

impl<S, T> Service<HttpRequest> for ExternalAuth<S, T>
where
    S: Service<HttpRequest, Response = HttpResponse, Error = HttpServiceError>
        + Clone
        + Send
        + 'static,
    S::Future: Send,
    T: Service<(), Response = ExternalAccessToken, Error = ExternalTokenError>
        + Clone
        + Send
        + 'static,
    T::Future: Send,
{
    type Response = HttpResponse;
    type Error = HttpServiceError;
    type Future = ResponseFuture<Result<HttpResponse, HttpServiceError>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut request: HttpRequest) -> Self::Future {
        let mut inner = replace_ready_service(&mut self.inner);
        let source = self.source.clone();
        Box::pin(async move {
            // Read exactly once per attempt and either send that token or fail. A caller that
            // observes reads relies on the last read of a successful operation being the token
            // that authenticated it.
            let token = source.oneshot(()).await.map_err(ExternalAuthError::from)?;
            if request
                .extensions()
                .get::<RejectedToken>()
                .is_some_and(|RejectedToken(rejected)| rejected == &token)
            {
                return Err(ExternalAuthError::Rejected.into());
            }

            let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.secret()))
                .map_err(http::Error::from)?;
            authorization.set_sensitive(true);
            request.headers_mut().remove("x-api-key");
            request.headers_mut().insert(AUTHORIZATION, authorization);

            let mut response = inner.call(request).await?;
            response.extensions_mut().insert(SentToken(token));
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use bytes::Bytes;
    use futures::FutureExt;
    use http::{Method, Request, Response};
    use rover_http::{BodyExt, Full, test::MockHttpService};
    use rover_tower::test::MockCloneService;
    use rstest::rstest;
    use speculoos::prelude::*;
    use tower::{ServiceBuilder, retry::RetryLayer};

    use super::*;
    use crate::external_token::{
        ExternalTokenFailure, ExternalTokenOrigin, mock::MockTokenSourceService,
    };

    /// What the network saw for one attempt.
    #[derive(Debug, PartialEq, Eq)]
    struct Attempt {
        authorization: Option<String>,
        sensitive: bool,
        api_key: Option<String>,
        retries: u32,
    }

    /// The outcome of an operation: a status the server returned, or a terminal auth failure.
    type Outcome = Result<StatusCode, Option<ExternalAuthError>>;

    fn source_failure() -> ExternalTokenError {
        ExternalTokenError {
            origin: ExternalTokenOrigin::Environment,
            path: "application/access-token".into(),
            kind: ExternalTokenFailure::Missing,
        }
    }

    fn transient() -> ExternalAuthPolicy {
        ExternalAuthPolicy::with_transient_retries(RetryPolicy::new(Duration::from_secs(30)))
    }

    /// Runs one operation where the source yields `tokens` in turn and the server answers with
    /// `statuses` in turn. Each list must be used up exactly.
    async fn run(
        policy: ExternalAuthPolicy,
        tokens: Vec<Result<&'static str, ExternalTokenError>>,
        statuses: Vec<u16>,
    ) -> (Outcome, Vec<Attempt>) {
        let mut source = MockTokenSourceService::new();
        source
            .expect_poll_ready()
            .returning(|_| Poll::Ready(Ok(())));
        let reads = tokens.len();
        let mut tokens = VecDeque::from(tokens);
        source.expect_call().times(reads).returning(move |_| {
            ready(
                tokens
                    .pop_front()
                    .unwrap()
                    .map(|token| ExternalAccessToken::parse(token.as_bytes()).unwrap()),
            )
        });

        let attempts = Arc::new(Mutex::new(Vec::new()));
        let seen = attempts.clone();
        let mut http = MockHttpService::new();
        http.expect_poll_ready().returning(|_| Poll::Ready(Ok(())));
        let sends = statuses.len();
        let mut statuses = VecDeque::from(statuses);
        http.expect_call().times(sends).returning(move |request| {
            let header = |name| {
                request
                    .headers()
                    .get(name)
                    .map(|value: &HeaderValue| value.to_str().unwrap().to_owned())
            };
            seen.lock().unwrap().push(Attempt {
                authorization: header(AUTHORIZATION.as_str()),
                sensitive: request
                    .headers()
                    .get(AUTHORIZATION)
                    .is_some_and(HeaderValue::is_sensitive),
                api_key: header("x-api-key"),
                retries: RetryCount::of(&request).0,
            });
            ready(Ok(Response::builder()
                .status(statuses.pop_front().unwrap())
                .body(Full::default())
                .unwrap()))
        });

        let service = ServiceBuilder::new()
            .layer(RetryLayer::new(policy))
            .layer(ExternalAuthLayer::new(MockCloneService::new(source)))
            .service(MockCloneService::new(http));
        let request = Request::builder()
            .method(Method::POST)
            .uri("https://platform.example/api/graphql")
            .header("x-api-key", "stale-api-key")
            .body(Full::new(Bytes::from_static(b"{}")))
            .unwrap();

        let outcome = service
            .oneshot(request)
            .await
            .map(|response| response.status())
            .map_err(|error| external_auth_error(&error).cloned());
        let attempts = std::mem::take(&mut *attempts.lock().unwrap());
        (outcome, attempts)
    }

    fn sent(token: &str, retries: u32) -> Attempt {
        Attempt {
            authorization: Some(format!("Bearer {token}")),
            sensitive: true,
            api_key: None,
            retries,
        }
    }

    #[rstest]
    #[case::unauthorized(401)]
    #[case::not_acceptable(406)]
    #[tokio::test(start_paused = true)]
    async fn a_rejection_is_resent_once_with_the_replacement_token(#[case] status: u16) {
        let (outcome, attempts) = run(transient(), vec![Ok("A"), Ok("B")], vec![status, 200]).await;

        assert_that!(outcome).is_equal_to(Ok(StatusCode::OK));
        assert_that!(attempts).is_equal_to(vec![sent("A", 0), sent("B", 1)]);
    }

    #[rstest]
    #[case::with_transient_retries(transient())]
    #[case::without_transient_retries(ExternalAuthPolicy::without_transient_retries())]
    #[tokio::test(start_paused = true)]
    async fn an_unchanged_token_is_rejected_without_being_resent(
        #[case] policy: ExternalAuthPolicy,
    ) {
        let (outcome, attempts) = run(policy, vec![Ok("A"), Ok("A")], vec![401]).await;

        assert_that!(outcome).is_equal_to(Err(Some(ExternalAuthError::Rejected)));
        assert_that!(attempts).is_equal_to(vec![sent("A", 0)]);
    }

    #[rstest]
    #[case::with_transient_retries(transient())]
    #[case::without_transient_retries(ExternalAuthPolicy::without_transient_retries())]
    #[tokio::test(start_paused = true)]
    async fn a_second_rejection_is_rejected(#[case] policy: ExternalAuthPolicy) {
        let (outcome, attempts) = run(policy, vec![Ok("A"), Ok("B")], vec![401, 406]).await;

        assert_that!(outcome).is_equal_to(Err(Some(ExternalAuthError::Rejected)));
        assert_that!(attempts).is_equal_to(vec![sent("A", 0), sent("B", 1)]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_resend_and_transient_retries_share_one_operation() {
        // A transient failure, the one resend, another transient failure, then a rejection
        // that can no longer be resent. Every attempt reads the source again.
        let (outcome, attempts) = run(
            transient(),
            vec![Ok("A"), Ok("B"), Ok("C"), Ok("D")],
            vec![503, 401, 503, 401],
        )
        .await;

        assert_that!(outcome).is_equal_to(Err(Some(ExternalAuthError::Rejected)));
        assert_that!(attempts).is_equal_to(vec![
            sent("A", 0),
            sent("B", 1),
            sent("C", 2),
            sent("D", 3),
        ]);
    }

    #[rstest]
    #[case::transient_failure(
        vec![Ok("A")],
        vec![503],
        Ok(StatusCode::SERVICE_UNAVAILABLE),
        vec![sent("A", 0)]
    )]
    #[case::rejection(
        vec![Ok("A"), Ok("B")],
        vec![401, 200],
        Ok(StatusCode::OK),
        vec![sent("A", 0), sent("B", 1)]
    )]
    #[tokio::test(start_paused = true)]
    async fn without_transient_retries_only_a_rejection_is_resent(
        #[case] tokens: Vec<Result<&'static str, ExternalTokenError>>,
        #[case] statuses: Vec<u16>,
        #[case] expected: Outcome,
        #[case] expected_attempts: Vec<Attempt>,
    ) {
        let (outcome, attempts) = run(
            ExternalAuthPolicy::without_transient_retries(),
            tokens,
            statuses,
        )
        .await;

        assert_that!(outcome).is_equal_to(expected);
        assert_that!(attempts).is_equal_to(expected_attempts);
    }

    #[rstest]
    #[case::first_attempt(vec![Err(source_failure())], vec![], vec![])]
    #[case::resend(vec![Ok("A"), Err(source_failure())], vec![401], vec![sent("A", 0)])]
    #[tokio::test(start_paused = true)]
    async fn a_source_failure_is_final(
        #[case] tokens: Vec<Result<&'static str, ExternalTokenError>>,
        #[case] statuses: Vec<u16>,
        #[case] expected_attempts: Vec<Attempt>,
    ) {
        let (outcome, attempts) = run(transient(), tokens, statuses).await;

        assert_that!(outcome).is_equal_to(Err(Some(ExternalAuthError::Source(source_failure()))));
        assert_that!(attempts).is_equal_to(expected_attempts);
    }

    #[tokio::test(start_paused = true)]
    async fn a_rejection_without_a_sent_token_is_rejected_without_a_resend() {
        // A policy with no `ExternalAuthLayer` below it has nothing to compare a replacement with.
        let mut http = MockHttpService::new();
        http.expect_poll_ready().returning(|_| Poll::Ready(Ok(())));
        http.expect_call().once().returning(|_| {
            ready(Ok(Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(Full::default())
                .unwrap()))
        });
        let service = RetryLayer::new(transient()).layer(MockCloneService::new(http));

        let outcome = service
            .oneshot(Request::new(Full::default()))
            .await
            .map(|response| response.status())
            .map_err(|error| external_auth_error(&error).cloned());

        assert_that!(outcome).is_equal_to(Err(Some(ExternalAuthError::Rejected)));
    }

    #[tokio::test]
    async fn the_request_is_otherwise_sent_unchanged() {
        let mut source = MockTokenSourceService::new();
        source
            .expect_poll_ready()
            .returning(|_| Poll::Ready(Ok(())));
        source
            .expect_call()
            .once()
            .returning(|_| ready(Ok(ExternalAccessToken::parse(b"A").unwrap())));
        let received = Arc::new(Mutex::new(None));
        let seen = received.clone();
        let mut http = MockHttpService::new();
        http.expect_poll_ready().returning(|_| Poll::Ready(Ok(())));
        http.expect_call().once().returning(move |request| {
            let (parts, body) = request.into_parts();
            let body = body.collect().now_or_never().unwrap().unwrap().to_bytes();
            *seen.lock().unwrap() = Some((
                parts.method,
                parts.uri.to_string(),
                parts.headers.get("x-preserved").cloned(),
                body,
            ));
            ready(Ok(Response::new(Full::default())))
        });
        let service = ExternalAuthLayer::new(MockCloneService::new(source))
            .layer(MockCloneService::new(http));

        let result = service
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("https://platform.example/api/graphql")
                    .header("x-preserved", "kept")
                    .body(Full::new(Bytes::from_static(b"{\"query\":\"{me{id}}\"}")))
                    .unwrap(),
            )
            .await
            .map(|response| response.status());

        assert_that!(result.ok()).is_equal_to(Some(StatusCode::OK));
        assert_that!(received.lock().unwrap().take()).is_equal_to(Some((
            Method::POST,
            "https://platform.example/api/graphql".to_owned(),
            Some(HeaderValue::from_static("kept")),
            Bytes::from_static(b"{\"query\":\"{me{id}}\"}"),
        )));
    }
}
