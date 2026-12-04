mod config;
pub(crate) mod grants;
mod login;
mod logout;
mod whoami;

use clap::{Parser, Subcommand};

pub use self::config::OauthConfig;
pub(crate) use self::config::OauthConfigSource;
use crate::{
    RoverResult,
    cli::RoverOutputFormatKind,
    options::{OutputOpts, ProfileOpt},
    utils::client::StudioClientConfig,
};

#[derive(Debug, Parser)]
pub struct Auth {
    #[clap(subcommand)]
    command: AuthCommand,
}

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Log in via your browser to authenticate `rover` with Apollo
    Login(login::Login),
    /// Log out, clearing your stored OAuth session
    Logout(logout::Logout),
    /// Display the identity of the currently authenticated profile
    Whoami(whoami::WhoAmI),
    /// Manage OAuth grants
    Grants(grants::Grants),
}

impl Auth {
    pub(crate) const fn can_authenticate(&self) -> bool {
        matches!(
            self.command,
            AuthCommand::Whoami(_) | AuthCommand::Grants(_)
        )
    }

    pub(crate) async fn run(
        &self,
        client_config: StudioClientConfig,
        oauth: &impl OauthConfigSource,
        profile: &ProfileOpt,
        output_opts: &OutputOpts,
    ) -> RoverResult<crate::RoverOutput> {
        match &self.command {
            AuthCommand::Login(command) => {
                command
                    .run(
                        client_config.config,
                        oauth.oauth_config(&command.oauth_settings_used())?,
                        profile,
                    )
                    .await
            }
            AuthCommand::Logout(command) => {
                command
                    .run(
                        client_config.config,
                        oauth.oauth_config(&command.oauth_settings_used())?,
                        profile,
                    )
                    .await
            }
            AuthCommand::Whoami(command) => command.run(client_config, oauth, profile).await,
            AuthCommand::Grants(command) => {
                command
                    .run(
                        client_config,
                        &oauth.oauth_config(&command.oauth_settings_used())?,
                        profile,
                        output_opts.format_kind == RoverOutputFormatKind::Json,
                    )
                    .await
            }
        }
    }
}
