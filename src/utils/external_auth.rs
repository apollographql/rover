use rover_auth::external_auth::ExternalAuthError;
use rover_client::RoverClientError;

/// The external authentication failure an error reports, at its root or as a client error.
///
/// `rover-client` recovers the failure from the HTTP layer once, so a caller never needs to
/// search further down the error chain.
pub(crate) fn external_auth_failure(error: &anyhow::Error) -> Option<&ExternalAuthError> {
    error.downcast_ref::<ExternalAuthError>().or_else(|| {
        match error.downcast_ref::<RoverClientError>()? {
            RoverClientError::ExternalAuth(error) => Some(error),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use rover_auth::{
        external_auth::ExternalAuthError,
        external_token::{ExternalTokenError, ExternalTokenFailure, ExternalTokenOrigin},
    };
    use rover_http::HttpServiceError;
    use rstest::rstest;
    use speculoos::prelude::*;

    use crate::{RoverError, RoverErrorCode};

    #[rstest]
    #[case::empty(ExternalTokenFailure::EmptyLocation, RoverErrorCode::E066)]
    #[case::missing(ExternalTokenFailure::Missing, RoverErrorCode::E067)]
    #[case::unreadable(ExternalTokenFailure::Unreadable, RoverErrorCode::E068)]
    #[case::unresolvable(ExternalTokenFailure::UnresolvableLocation, RoverErrorCode::E069)]
    #[case::oversized(ExternalTokenFailure::TooLarge, RoverErrorCode::E070)]
    #[case::invalid(ExternalTokenFailure::InvalidContents, RoverErrorCode::E071)]
    #[case::symlink(ExternalTokenFailure::SymbolicLink, RoverErrorCode::E072)]
    #[case::not_regular(ExternalTokenFailure::NotRegularFile, RoverErrorCode::E073)]
    #[case::file_owner(ExternalTokenFailure::FileOwner, RoverErrorCode::E074)]
    #[case::file_permissions(ExternalTokenFailure::FilePermissions, RoverErrorCode::E075)]
    #[case::directory_owner(ExternalTokenFailure::DirectoryOwner, RoverErrorCode::E076)]
    #[case::directory_permissions(ExternalTokenFailure::DirectoryPermissions, RoverErrorCode::E077)]
    fn external_auth_source_categories_have_distinct_stable_codes(
        #[case] kind: ExternalTokenFailure,
        #[case] code: RoverErrorCode,
    ) {
        let error = RoverError::new(ExternalAuthError::Source(ExternalTokenError {
            origin: ExternalTokenOrigin::Environment,
            path: "token-source".into(),
            kind,
        }));

        assert_that!(error.code()).is_some().is_equal_to(code);
        assert_that!(error.outcome()).is_equal_to(sputnik::Outcome::UserError);
    }

    #[rstest]
    #[case::rejection(ExternalAuthError::Rejected, RoverErrorCode::E078)]
    #[case::permission(ExternalAuthError::PermissionDenied, RoverErrorCode::E080)]
    fn external_auth_error_codes_survive_transport_wrappers(
        #[case] diagnostic: ExternalAuthError,
        #[case] code: RoverErrorCode,
    ) {
        let error = RoverError::new(rover_client::RoverClientError::studio_service(
            rover_graphql::GraphQLServiceError::<()>::UpstreamService(Box::new(
                HttpServiceError::from(diagnostic),
            )),
        ));

        assert_that!(error.code()).is_some().is_equal_to(code);
        assert_that!(error.outcome()).is_equal_to(sputnik::Outcome::UserError);
    }
}
