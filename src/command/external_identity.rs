use rover_auth::external_token::ExternalAccessToken;
use rover_client::{
    RoverClientError,
    blocking::ExternalTokenCapture,
    operations::config::who_am_i::{
        Actor, RegistryIdentity, WHO_AM_I_ATTEMPT_TIMEOUT, WhoAmI, WhoAmIRequest,
    },
};
use rover_std::Style;
use tower::ServiceExt;

use crate::{
    RoverResult,
    command::CliOutput,
    options::ProfileOpt,
    utils::{client::StudioClientConfig, external_auth::ExternalTokenOriginDisplay, table},
};

#[derive(Debug, thiserror::Error)]
enum ExternalIdentityError {
    #[error("An external credential source was not selected.")]
    MissingSource,
    #[error("The successful identity lookup did not capture its credential.")]
    MissingCapturedToken,
}

/// Shared Platform API identity output, with no inferred OAuth grant type.
#[derive(Debug)]
pub(crate) struct ExternalIdentityOutput {
    identity: RegistryIdentity,
    origin: String,
    unmasked_token: Option<ExternalAccessToken>,
}

impl ExternalIdentityOutput {
    pub(crate) async fn fetch(
        client_config: &StudioClientConfig,
        profile: &ProfileOpt,
        insecure_unmask_key: bool,
    ) -> RoverResult<Self> {
        let client = client_config.get_authenticated_client(profile)?;
        let origin = ExternalTokenOriginDisplay::new(
            client
                .external_token_source()
                .ok_or(ExternalIdentityError::MissingSource)?
                .origin(),
        )?
        .to_string();
        let capture = insecure_unmask_key.then(ExternalTokenCapture::default);
        let service = match &capture {
            Some(capture) => client.studio_graphql_service_with_external_token_capture(
                capture.clone(),
                WHO_AM_I_ATTEMPT_TIMEOUT,
            )?,
            None => client.studio_graphql_service_with_attempt_timeout(WHO_AM_I_ATTEMPT_TIMEOUT)?,
        };
        let result = WhoAmI::new(service)
            .oneshot(WhoAmIRequest::new(client.get_credential_origin()))
            .await;
        // Read before the error is reported: a failed lookup only clears the capture.
        let captured = capture.map(|capture| capture.take_for(&result));
        let identity = result
            // Both a missing identity and a body-level rejection arrive as an invalid key.
            .map_err(|error| match RoverClientError::from(error) {
                RoverClientError::InvalidKey => {
                    crate::RoverError::new(rover_auth::external_auth::ExternalAuthError::Rejected)
                }
                error => crate::RoverError::from(error),
            })?;
        let unmasked_token = captured
            .map(|token| token.ok_or(ExternalIdentityError::MissingCapturedToken))
            .transpose()?;
        Ok(Self {
            identity,
            origin,
            unmasked_token,
        })
    }

    /// The graph's ID, reported like the stored-credential identity output.
    fn graph_id(&self) -> Option<&str> {
        matches!(self.identity.key_actor_type, Actor::GRAPH).then_some(self.identity.id.as_str())
    }

    fn graph_title(&self) -> Option<&str> {
        matches!(self.identity.key_actor_type, Actor::GRAPH)
            .then_some(self.identity.graph_title.as_deref())
            .flatten()
    }

    /// The user or service account's ID, reported like the stored-credential identity output.
    fn user_id(&self) -> Option<&str> {
        matches!(
            self.identity.key_actor_type,
            Actor::USER | Actor::SERVICE_ACCOUNT
        )
        .then_some(self.identity.id.as_str())
    }

    fn access_token(&self) -> &str {
        self.unmasked_token
            .as_ref()
            .map_or("[REDACTED]", ExternalAccessToken::secret)
    }
}

impl CliOutput for ExternalIdentityOutput {
    fn text(&self) -> String {
        let mut table = table::get_table();
        table.add_row(vec![
            Style::WhoAmIKey.paint("Key Type"),
            self.identity.key_actor_type.to_string(),
        ]);
        if let Some(graph_id) = self.graph_id() {
            table.add_row(vec![&Style::WhoAmIKey.paint("Graph ID"), graph_id]);
        }
        if let Some(title) = self.graph_title() {
            table.add_row(vec![&Style::WhoAmIKey.paint("Graph Title"), title]);
        }
        if let Some(user_id) = self.user_id() {
            table.add_row(vec![&Style::WhoAmIKey.paint("User ID"), user_id]);
        }
        table.add_row(vec![&Style::WhoAmIKey.paint("Origin"), &self.origin]);
        table.add_row(vec![
            &Style::WhoAmIKey.paint("Access Token"),
            self.access_token(),
        ]);
        table.to_string()
    }

    fn json(&self) -> Result<serde_json::Value, serde_json::Error> {
        Ok(serde_json::json!({
            "key_type": self.identity.key_actor_type.to_string(),
            "graph_id": self.graph_id(),
            "graph_title": self.graph_title(),
            "user_id": self.user_id(),
            "origin": self.origin,
            "access_token": self.access_token(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use rover_auth::external_token::ExternalTokenOrigin;
    use rover_client::{blocking::StudioCredentialOrigin, operations::config::who_am_i::Actor};
    use rstest::{fixture, rstest};
    use speculoos::prelude::*;

    use super::*;
    use crate::{RoverOutput, options::JsonOutput};

    #[fixture]
    fn output() -> ExternalIdentityOutput {
        ExternalIdentityOutput {
            identity: RegistryIdentity {
                id: "account-id".to_string(),
                graph_title: None,
                key_actor_type: Actor::USER,
                credential_origin: StudioCredentialOrigin::External(ExternalTokenOrigin::Option),
            },
            origin: "--access-token-file".to_string(),
            unmasked_token: None,
        }
    }

    #[rstest]
    fn external_identity_json_uses_the_standard_envelope(output: ExternalIdentityOutput) {
        let output = RoverOutput::CliOutput(Box::new(output));
        insta::assert_json_snapshot!(JsonOutput::from(&output));
    }

    #[rstest]
    fn a_service_account_identity_reports_a_user_id(mut output: ExternalIdentityOutput) {
        output.identity.key_actor_type = Actor::SERVICE_ACCOUNT;
        output.identity.id = "service-account-id".to_string();

        assert_that!(output.json().unwrap()).is_equal_to(serde_json::json!({
            "key_type": Actor::SERVICE_ACCOUNT.to_string(),
            "graph_id": null,
            "graph_title": null,
            "user_id": "service-account-id",
            "origin": "--access-token-file",
            "access_token": "[REDACTED]",
        }));
    }

    #[rstest]
    fn external_identity_text_is_redacted(output: ExternalIdentityOutput) {
        let text = temp_env::with_var("NO_COLOR", Some("1"), || output.text());
        insta::assert_snapshot!(text);
    }

    #[rstest]
    fn external_graph_identity_reports_its_graph_title(mut output: ExternalIdentityOutput) {
        output.identity.key_actor_type = Actor::GRAPH;
        output.identity.id = "graph-id".to_string();
        output.identity.graph_title = Some("Graph title".to_string());
        let text = temp_env::with_var("NO_COLOR", Some("1"), || output.text());
        insta::assert_snapshot!("external_graph_identity_text", text);
        let output = RoverOutput::CliOutput(Box::new(output));
        insta::assert_json_snapshot!("external_graph_identity_json", JsonOutput::from(&output));
    }

    #[rstest]
    fn external_identity_unmasking_does_not_expose_the_token_in_debug(
        mut output: ExternalIdentityOutput,
    ) {
        output.unmasked_token = Some(ExternalAccessToken::parse(b"private-credential").unwrap());
        assert_that!(format!("{output:?}")).is_equal_to(
            "ExternalIdentityOutput { identity: RegistryIdentity { id: \"account-id\", graph_title: None, key_actor_type: USER, credential_origin: External(Option) }, origin: \"--access-token-file\", unmasked_token: Some(ExternalAccessToken([REDACTED])) }".to_string()
        );
        assert_that!(output.access_token()).is_equal_to("private-credential");
    }

    #[rstest]
    #[case::missing_source(
        ExternalIdentityError::MissingSource,
        "An external credential source was not selected."
    )]
    #[case::missing_capture(
        ExternalIdentityError::MissingCapturedToken,
        "The successful identity lookup did not capture its credential."
    )]
    fn external_identity_invariant_errors_have_safe_cli_diagnostics(
        #[case] error: ExternalIdentityError,
        #[case] message: &str,
    ) {
        let error = crate::RoverError::new(error);

        assert_that!(error.outcome()).is_equal_to(sputnik::Outcome::InternalError);
        assert_that!(serde_json::to_value(error).unwrap()).is_equal_to(serde_json::json!({
            "code": null,
            "message": message,
        }));
    }
}
