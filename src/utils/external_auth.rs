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
    #[case::empty(ExternalTokenFailure::EmptyLocation)]
    #[case::missing(ExternalTokenFailure::Missing)]
    #[case::unreadable(ExternalTokenFailure::Unreadable)]
    #[case::unresolvable(ExternalTokenFailure::UnresolvableLocation)]
    #[case::oversized(ExternalTokenFailure::TooLarge)]
    #[case::invalid(ExternalTokenFailure::InvalidContents)]
    #[case::symlink(ExternalTokenFailure::SymbolicLink)]
    #[case::not_regular(ExternalTokenFailure::NotRegularFile)]
    #[case::file_owner(ExternalTokenFailure::FileOwner)]
    #[case::file_permissions(ExternalTokenFailure::FilePermissions)]
    #[case::directory_owner(ExternalTokenFailure::DirectoryOwner)]
    #[case::directory_permissions(ExternalTokenFailure::DirectoryPermissions)]
    fn every_source_failure_shares_one_code_and_names_its_check(
        #[case] kind: ExternalTokenFailure,
    ) {
        let error = RoverError::new(ExternalAuthError::Source(ExternalTokenError {
            origin: ExternalTokenOrigin::Environment,
            path: "token-source".into(),
            kind,
        }));

        assert_that!(error.code())
            .is_some()
            .is_equal_to(RoverErrorCode::E066);
        assert_that!(error.outcome()).is_equal_to(sputnik::Outcome::UserError);
        assert_that!(error.to_string()).is_equal_to(format!(
            "error[E066]: External token source at 'token-source': {kind}\n"
        ));
    }

    #[rstest]
    #[case::rejection(ExternalAuthError::Rejected, RoverErrorCode::E067)]
    #[case::permission(ExternalAuthError::PermissionDenied, RoverErrorCode::E069)]
    fn external_auth_error_codes_survive_transport_wrappers(
        #[case] diagnostic: ExternalAuthError,
        #[case] code: RoverErrorCode,
    ) {
        let message = diagnostic.to_string();
        let error = RoverError::new(rover_client::RoverClientError::studio_service(
            rover_graphql::GraphQLServiceError::<()>::UpstreamService(Box::new(
                HttpServiceError::from(diagnostic),
            )),
        ));

        let rendered = format!("error[{code}]: {message}\n");
        assert_that!(error.code()).is_some().is_equal_to(code);
        assert_that!(error.outcome()).is_equal_to(sputnik::Outcome::UserError);
        assert_that!(error.to_string()).is_equal_to(rendered);
    }
}
