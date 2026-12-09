mod generate;
mod publish;

use clap::Parser;
pub use generate::Generate;
pub use publish::Publish;
use rover_print::print::Print;

use crate::{
    RoverOutput, RoverResult, command::persisted_queries, options::ProfileOpt,
    utils::client::StudioClientConfig,
};

#[derive(Debug, Parser)]
pub struct PersistedQueries {
    #[clap(subcommand)]
    command: Command,
}

#[derive(Debug, Parser)]
pub enum Command {
    /// Generate a persisted query manifest from GraphQL operation files
    Generate(persisted_queries::Generate),
    /// Persist a list of queries (or mutations) to a graph in Apollo Studio
    Publish(persisted_queries::Publish),
}

impl PersistedQueries {
    pub const fn requires_client_config(&self) -> bool {
        matches!(self.command, Command::Publish(_))
    }

    /// Only `publish` talks to the Platform API.
    pub(crate) const fn can_authenticate(&self) -> bool {
        self.requires_client_config()
    }

    pub async fn run<P: Print>(
        &self,
        client_config: Option<StudioClientConfig>,
        profile: &ProfileOpt,
        stderr: &P,
    ) -> RoverResult<RoverOutput> {
        match &self.command {
            Command::Generate(command) => command.run(stderr).await,
            Command::Publish(command) => {
                command
                    .run(
                        client_config.expect("publish requires client config"),
                        profile,
                    )
                    .await
            }
        }
    }
}
