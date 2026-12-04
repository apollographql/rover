use std::{collections::HashMap, time::Duration};

use apollo_federation_types::config::RouterVersion;
use camino::{Utf8Path, Utf8PathBuf};
use futures::{
    StreamExt,
    stream::{self, BoxStream},
};
use houston::{Config, Profile};
use rover_client::RoverClientError;
use rover_print::print::{Print, PrintExt};
use rover_std::{RoverStdError, debugln, errln, infoln, warnln};
use rover_studio::types::GraphRef;
use timber::Level;
use tokio::{process::Child, time::sleep};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;
use tower::{Service, ServiceExt};

use super::{
    binary::{RouterLog, RunRouterBinary, RunRouterBinaryError},
    config::{ReadRouterConfigError, RouterAddress, RunRouterConfig, remote::RemoteRouterConfig},
    hot_reload::{HotReloadEvent, HotReloadWatcher, RouterUpdateEvent},
    install::{InstallRouter, InstallRouterError},
    watchers::{
        dot_env::{DotEnvEvent, DotEnvReload, DotEnvWatcher},
        router_config::RouterConfigWatcher,
    },
};
use crate::{
    RoverError,
    command::dev::router::watchers::file::FileWatcher,
    composition::{CompositionError, events::CompositionEvent},
    options::{DEFAULT_PROFILE, LicenseAccepter, ProfileOpt},
    plugin::error::RequestOrigin,
    subtask::{Subtask, SubtaskRunStream, SubtaskRunUnit},
    utils::{
        client::StudioClientConfig,
        effect::{
            exec::ExecCommandConfig,
            install::InstallBinary,
            read_file::ReadFile,
            write_file::{WriteFile, WriteFileRequest},
        },
        lifecycle,
    },
};

struct AuthEnv {
    env: HashMap<String, String>,
    credential_warning_emitted: bool,
}

pub struct RunRouter<S> {
    pub(crate) state: S,
}

impl Default for RunRouter<state::Install> {
    fn default() -> Self {
        RunRouter {
            state: state::Install::default(),
        }
    }
}

impl RunRouter<state::Install> {
    pub async fn install(
        self,
        router_version: RouterVersion,
        origin: Option<RequestOrigin>,
        studio_client_config: StudioClientConfig,
        override_install_path: Option<Utf8PathBuf>,
        elv2_license_accepter: LicenseAccepter,
        skip_update: bool,
    ) -> Result<RunRouter<state::LoadLocalConfig>, InstallRouterError> {
        let install_binary =
            InstallRouter::new(router_version, studio_client_config).requested_by(origin);
        let binary = install_binary
            .install(override_install_path, elv2_license_accepter, skip_update)
            .await?;
        Ok(RunRouter {
            state: state::LoadLocalConfig { binary },
        })
    }
}

impl RunRouter<state::LoadLocalConfig> {
    pub async fn load_config<ReadF>(
        self,
        read_file_impl: &ReadF,
        router_address: RouterAddress,
        config_path: Option<Utf8PathBuf>,
    ) -> Result<RunRouter<state::LoadRemoteConfig>, ReadRouterConfigError>
    where
        ReadF: ReadFile<Error = RoverStdError>,
    {
        let config = RunRouterConfig::default()
            .with_address(router_address)
            .with_config(read_file_impl, config_path.as_ref())
            .await?;
        if let Some(config_path) = config_path.clone() {
            // This is a somewhat misleading place to alert users that their config is being
            // watched (because there's no watching logic _here_); look at the
            // RunRouter<state::Watch> impl for the actual watching logic
            infoln!(
                "Watching {} for changes",
                config_path.as_std_path().display()
            );
        }
        Ok(RunRouter {
            state: state::LoadRemoteConfig {
                binary: self.state.binary,
                config,
                config_path,
            },
        })
    }
}

impl RunRouter<state::LoadRemoteConfig> {
    pub async fn load_remote_config(
        self,
        client_config: StudioClientConfig,
        profile: ProfileOpt,
        graph_ref: Option<GraphRef>,
        home_override: Option<String>,
        api_key_override: Option<String>,
    ) -> RunRouter<state::Run> {
        let state = match graph_ref {
            Some(graph_ref) => {
                let remote_config = RemoteRouterConfig::load(
                    client_config,
                    profile,
                    graph_ref.clone(),
                    home_override,
                    api_key_override,
                )
                .await;
                state::Run {
                    binary: self.state.binary,
                    config: self.state.config,
                    config_path: self.state.config_path,
                    remote_config: Some(remote_config),
                }
            }
            None => state::Run {
                binary: self.state.binary,
                config: self.state.config,
                config_path: self.state.config_path,
                remote_config: None,
            },
        };
        RunRouter { state }
    }
}

impl RunRouter<state::Run> {
    #[allow(clippy::too_many_arguments)]
    pub async fn run<Spawn, WriteFile>(
        self,
        mut write_file: WriteFile,
        spawn: Spawn,
        temp_router_dir: &Utf8Path,
        studio_client_config: StudioClientConfig,
        supergraph_schema: &str,
        profile: ProfileOpt,
        home_override: Option<String>,
        api_key_override: Option<String>,
        log_level: Option<Level>,
        supergraph_output: Option<Utf8PathBuf>,
        license: Option<Utf8PathBuf>,
        graph_ref_setting: Option<String>,
        stderr: &impl Print,
    ) -> Result<RunRouter<state::Watch>, RunRouterBinaryError>
    where
        Spawn: Service<ExecCommandConfig, Response = Child> + Send + Clone + 'static,
        Spawn::Error: std::error::Error + Send + Sync,
        Spawn::Future: Send,
        WriteFile: Service<WriteFileRequest, Response = ()> + Send + Clone + 'static,
        WriteFile::Error: std::error::Error + Send + Sync,
        WriteFile::Future: Send,
    {
        let write_file = write_file
            .ready()
            .await
            .map_err(|err| RunRouterBinaryError::ServiceReadyError { err: Box::new(err) })?;
        let hot_reload_config_path = temp_router_dir.join("config.yaml");
        tracing::debug!(
            "Creating temporary router config path at {}",
            hot_reload_config_path
        );

        let raw_config = self.state.config.raw_config();

        write_file
            .call(
                WriteFileRequest::builder()
                    .path(hot_reload_config_path.clone())
                    .contents(raw_config.into_bytes())
                    .build(),
            )
            .await
            .map_err(|err| RunRouterBinaryError::WriteFileError {
                path: hot_reload_config_path.clone(),
                err: Box::new(err),
            })?;

        let hot_reload_schema_path =
            supergraph_output.unwrap_or_else(|| temp_router_dir.join("supergraph.graphql"));
        tracing::debug!(
            "Writing supergraph schema (watched for hot reload) to {}",
            hot_reload_schema_path
        );
        write_file
            .call(
                WriteFileRequest::builder()
                    .path(hot_reload_schema_path.clone())
                    .contents(supergraph_schema.as_bytes().to_vec())
                    .build(),
            )
            .await
            .map_err(|err| RunRouterBinaryError::WriteFileError {
                path: hot_reload_schema_path.clone(),
                err: Box::new(err),
            })?;

        let AuthEnv {
            env,
            credential_warning_emitted,
        } = if studio_client_config.has_external_authentication() {
            self.external_auth_env(api_key_override, graph_ref_setting.clone())
        } else {
            self.auth_env(
                profile,
                home_override,
                api_key_override,
                graph_ref_setting.clone(),
            )
        };
        self.notify_if_credential_free(
            graph_ref_setting.is_some(),
            &license,
            credential_warning_emitted,
            studio_client_config.has_external_authentication() && !env.contains_key("APOLLO_KEY"),
            stderr,
        );

        let listen_address = *self.state.config.address();
        let run_router_binary = RunRouterBinary::builder()
            .router_binary(self.state.binary.clone())
            .config_path(hot_reload_config_path.clone())
            .supergraph_schema_path(hot_reload_schema_path.clone())
            .env(env.clone())
            .and_log_level(log_level)
            .listen_address(listen_address)
            .and_license(license)
            .spawn(spawn)
            .children(lifecycle::Children::global())
            .build();

        let (router_logs, run_router_binary_subtask): (
            UnboundedReceiverStream<Result<RouterLog, RunRouterBinaryError>>,
            _,
        ) = Subtask::new(run_router_binary);

        let cancellation_token = CancellationToken::new();
        SubtaskRunUnit::run(run_router_binary_subtask, Some(cancellation_token.clone()));

        self.wait_for_healthy_router(&studio_client_config).await?;

        Ok(RunRouter {
            state: state::Watch {
                cancellation_token,
                config_path: self.state.config_path,
                hot_reload_config_path,
                hot_reload_schema_path,
                router_logs,
                env,
            },
        })
    }

    /// Reports a credential-free router unless an offline license or an earlier warning
    /// already accounts for it. External authentication cannot supply the router's key.
    fn notify_if_credential_free(
        &self,
        graph_ref_from_setting: bool,
        license: &Option<Utf8PathBuf>,
        already_warned: bool,
        external_without_key: bool,
        stderr: &impl Print,
    ) {
        if license.is_some() || already_warned {
            return;
        }
        if external_without_key {
            stderr.infoln(
                "Running without GraphOS credentials. The access token file authenticates Rover, not the router. GraphOS Router Enterprise features and @connect are disabled. Set APOLLO_KEY to a graph API key, or pass --license, to enable them."
            );
        } else if !self.has_usable_graph_ref(graph_ref_from_setting) {
            stderr.infoln(
                "Running without GraphOS credentials. GraphOS Router Enterprise features and @connect are disabled. Pass --graph-ref, set APOLLO_KEY/APOLLO_GRAPH_REF, or pass --license to enable them."
            );
        }
    }

    /// A graph ref reaches the spawned router because `--graph-ref` resolved a
    /// `RemoteRouterConfig`, or because `APOLLO_GRAPH_REF` resolved to a real value from either
    /// the environment or the active profile (FR6/FR90): the router process inherits Rover's
    /// environment (see `router::binary`'s use of `Command::envs`, which never calls
    /// `env_clear`), so a real env var reaches the router on its own, while a profile-resolved
    /// value needs `auth_env` to insert it explicitly (see below).
    const fn has_usable_graph_ref(&self, graph_ref_from_setting: bool) -> bool {
        self.state.remote_config.is_some() || graph_ref_from_setting
    }

    fn external_auth_env(
        &self,
        api_key_override: Option<String>,
        graph_ref_setting: Option<String>,
    ) -> AuthEnv {
        let mut env = HashMap::from_iter([("APOLLO_ROVER".to_string(), "true".to_string())]);
        // A resolved remote config already holds the router's key; otherwise use the override.
        let key = match &self.state.remote_config {
            Some(config) => config.api_key().clone(),
            None => api_key_override.filter(|key| !key.is_empty()),
        };
        if let Some(key) = key {
            env.insert("APOLLO_KEY".to_string(), key);
        }
        if let Some(graph_ref) = self
            .state
            .remote_config
            .as_ref()
            .map(|config| config.graph_ref().to_string())
            .or(graph_ref_setting)
        {
            env.insert("APOLLO_GRAPH_REF".to_string(), graph_ref);
        }
        AuthEnv {
            env,
            credential_warning_emitted: false,
        }
    }

    fn auth_env(
        &self,
        profile: ProfileOpt,
        home_override: Option<String>,
        api_key_override: Option<String>,
        graph_ref_setting: Option<String>,
    ) -> AuthEnv {
        let mut env = HashMap::from_iter([("APOLLO_ROVER".to_string(), "true".to_string())]);
        let mut credential_warning_emitted = false;

        // We set the APOLLO_KEY here, but it might be overridden by RemoteRouterConfig. That
        // struct takes the who_am_i service, gets an identity, and checks whether the
        // associated API key (if present) is of a graph-level actor; if it is, we overwrite
        // the env key with it because we know it's associated with the target graph_ref
        match &self.state.remote_config {
            Some(remote_config) => {
                if let Some(api_key) = remote_config.api_key().clone() {
                    env.insert("APOLLO_KEY".to_string(), api_key);
                }
                env.insert(
                    "APOLLO_GRAPH_REF".to_string(),
                    remote_config.graph_ref().to_string(),
                );
            }
            None => {
                // `--graph-ref` didn't resolve a `RemoteRouterConfig`, so
                // nothing has set `APOLLO_GRAPH_REF` in `env` yet. A real
                // env var already reaches the spawned router through plain
                // inheritance (`router::binary`'s use of `Command::envs`
                // never calls `env_clear`) - but a profile-resolved value
                // was never a real env var for that inheritance to catch
                // (FR90), so it needs inserting explicitly here.
                if let Some(graph_ref) = graph_ref_setting {
                    env.insert("APOLLO_GRAPH_REF".to_string(), graph_ref);
                }
                match Config::new(home_override.as_ref(), api_key_override).and_then(|config| {
                    Profile::new(&profile.profile_name, &config).get_credential()
                }) {
                    Ok(credential) => {
                        env.insert("APOLLO_KEY".to_string(), credential.api_key);
                    }
                    Err(err) => {
                        if profile.profile_name != DEFAULT_PROFILE {
                            warnln!(
                                "Could not retrieve APOLLO_KEY for profile {}.\n{}\nContinuing to load router without an APOLLO_KEY",
                                profile.profile_name,
                                err
                            );
                            credential_warning_emitted = true;
                        }
                    }
                };
            }
        }
        AuthEnv {
            env,
            credential_warning_emitted,
        }
    }

    async fn wait_for_healthy_router(
        &self,
        studio_client_config: &StudioClientConfig,
    ) -> Result<(), RunRouterBinaryError> {
        if !self.state.config.health_check_enabled() {
            tracing::info!(
                "Router healthcheck disabled in the router's configuration. The router might emit errors when starting up, potentially failing to start."
            );
            return Ok(());
        }

        // We hardcode the endpoint and port; if they're missing now, we've lost that bit of code
        let mut healthcheck_endpoint = match self.state.config.health_check_endpoint() {
            Some(endpoint) => endpoint.to_string(),
            None => {
                return Err(RunRouterBinaryError::Internal {
                    dependency: "Router Config Validation".to_string(),
                    err: String::from(
                        "Router Config passed validation incorrectly, healthchecks are enabled but missing an endpoint",
                    ),
                });
            }
        };

        healthcheck_endpoint.push_str(&self.state.config.health_check_path());
        let healthcheck_client = studio_client_config.get_reqwest_client().map_err(|err| {
            RunRouterBinaryError::Internal {
                dependency: "Reqwest Client".to_string(),
                err: format!("Failed to get client: {err}"),
            }
        })?;

        let healthcheck_request = healthcheck_client
            .get(format!("http://{healthcheck_endpoint}"))
            .build()
            .map_err(|err| RunRouterBinaryError::Internal {
                dependency: "Reqwest Client".to_string(),
                err: format!("Failed to build healthcheck request: {err}"),
            })?;

        // Wait for the router to become healthy before continuing by checking its health endpoint,
        // waiting only 10s
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut success = false;
            while !success {
                sleep(Duration::from_millis(250)).await;

                let Some(request) = healthcheck_request.try_clone() else {
                    return Err(RunRouterBinaryError::Internal {
                        dependency: "Reqwest Client".to_string(),
                        err: "Failed to clone healthcheck request".to_string(),
                    });
                };

                tracing::debug!("sending health check ping to the router process");
                debugln!("sending router health check");

                if let Ok(res) = healthcheck_client.execute(request).await {
                    success = res.status().is_success();
                    if success {
                        tracing::debug!("health check successful!");
                        debugln!("health check successful!");
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|_err| {
            tracing::error!("health check failed");
            RunRouterBinaryError::HealthCheckFailed
        })?
    }
}

impl RunRouter<state::Watch> {
    pub async fn watch_for_changes<WriteF>(
        self,
        write_file_impl: WriteF,
        composition_messages: BoxStream<'static, CompositionEvent>,
    ) -> RunRouter<state::Abort>
    where
        WriteF: WriteFile + Send + Clone + 'static,
    {
        tracing::info!("Watching for subgraph changes");
        let (router_config_updates, config_watcher_subtask) =
            if let Some(config_path) = self.state.config_path.clone() {
                let config_watcher = RouterConfigWatcher::new(FileWatcher::new(config_path));
                let (events, subtask): (UnboundedReceiverStream<RouterUpdateEvent>, _) =
                    Subtask::new(config_watcher);
                (Some(events), Some(subtask))
            } else {
                (None, None)
            };

        let (dot_env_updates, dot_env_watcher_subtask) = if dotenvy::dotenv().is_ok() {
            tracing::info!("Watching for .env changes");
            let dot_env_watcher = DotEnvWatcher::new();
            let (events, subtask): (UnboundedReceiverStream<DotEnvEvent>, _) =
                Subtask::new(dot_env_watcher);
            (Some(events), Some(subtask))
        } else {
            (None, None)
        };

        let composition_messages =
            tokio_stream::StreamExt::filter_map(composition_messages, |event| match event {
                CompositionEvent::Error(CompositionError::Build { source, .. }) => {
                    let number_of_subgraphs = source.len();
                    let error_to_output = RoverError::from(RoverClientError::BuildErrors {
                        source,
                        num_subgraphs: number_of_subgraphs,
                    });
                    eprintln!("{error_to_output}");
                    None
                }
                CompositionEvent::Error(err) => {
                    tracing::error!("Composition error {:?}", err);
                    errln!(
                        "Error occurred when composing supergraph\n{}",
                        rover_std::format_error_chain(&err)
                    );
                    None
                }
                CompositionEvent::Success(success) => Some(RouterUpdateEvent::SchemaChanged {
                    schema: success.supergraph_sdl().to_string(),
                }),
                _ => None,
            })
            .boxed();

        let hot_reload_watcher = HotReloadWatcher::builder()
            .config(self.state.hot_reload_config_path)
            .schema(self.state.hot_reload_schema_path.clone())
            .write_file_impl(write_file_impl)
            .build();

        let (hot_reload_events, hot_reload_subtask): (UnboundedReceiverStream<HotReloadEvent>, _) =
            Subtask::new(hot_reload_watcher);

        let mut streams: Vec<_> = vec![];
        streams.push(composition_messages.boxed());

        if let Some(stream) = router_config_updates {
            streams.push(stream.boxed());
        }

        if let (Some(dot_env_event_stream), Some(config_path)) =
            (dot_env_updates, self.state.config_path.clone())
        {
            // Emit RouterUpdateEvent::ConfigChanged for each .env change
            let dot_env_reload = DotEnvReload {
                router_config_path: config_path,
            };
            let (router_config_updates, dot_env_reload_subtask): (
                UnboundedReceiverStream<RouterUpdateEvent>,
                _,
            ) = Subtask::new(dot_env_reload);
            dot_env_reload_subtask.run(
                dot_env_event_stream.boxed(),
                Some(self.state.cancellation_token.clone()),
            );
            streams.push(router_config_updates.boxed());
        }

        let router_updates = stream::select_all(streams).boxed();

        SubtaskRunStream::run(
            hot_reload_subtask,
            router_updates.boxed(),
            Some(self.state.cancellation_token.clone()),
        );

        if let Some(subtask) = config_watcher_subtask {
            subtask.run(Some(self.state.cancellation_token.clone()))
        }
        if let Some(subtask) = dot_env_watcher_subtask {
            subtask.run(Some(self.state.cancellation_token.clone()))
        }

        RunRouter {
            state: state::Abort {
                cancellation_token: self.state.cancellation_token.clone(),
                hot_reload_events,
                router_logs: self.state.router_logs,
                hot_reload_schema_path: self.state.hot_reload_schema_path,
                env: self.state.env,
            },
        }
    }
}

impl RunRouter<state::Abort> {
    pub const fn router_logs(
        &mut self,
    ) -> &mut UnboundedReceiverStream<Result<RouterLog, RunRouterBinaryError>> {
        &mut self.state.router_logs
    }

    pub fn shutdown(&mut self) {
        self.state.cancellation_token.cancel();
    }
}

mod state {
    use std::collections::HashMap;

    use camino::Utf8PathBuf;
    use tokio_stream::wrappers::UnboundedReceiverStream;
    use tokio_util::sync::CancellationToken;

    use crate::command::dev::router::{
        binary::{RouterBinary, RouterLog, RunRouterBinaryError},
        config::{RouterConfigFinal, remote::RemoteRouterConfig},
        hot_reload::HotReloadEvent,
    };

    #[derive(Default)]
    pub struct Install {}
    pub struct LoadLocalConfig {
        pub binary: RouterBinary,
    }
    pub struct LoadRemoteConfig {
        pub binary: RouterBinary,
        pub config: RouterConfigFinal,
        pub config_path: Option<Utf8PathBuf>,
    }
    pub struct Run {
        pub binary: RouterBinary,
        pub config: RouterConfigFinal,
        pub config_path: Option<Utf8PathBuf>,
        pub remote_config: Option<RemoteRouterConfig>,
    }
    pub struct Watch {
        pub cancellation_token: CancellationToken,
        pub config_path: Option<Utf8PathBuf>,
        pub hot_reload_config_path: Utf8PathBuf,
        pub hot_reload_schema_path: Utf8PathBuf,
        pub router_logs: UnboundedReceiverStream<Result<RouterLog, RunRouterBinaryError>>,
        pub env: HashMap<String, String>,
    }
    pub struct Abort {
        pub router_logs: UnboundedReceiverStream<Result<RouterLog, RunRouterBinaryError>>,
        #[allow(unused)]
        pub hot_reload_events: UnboundedReceiverStream<HotReloadEvent>,
        #[allow(unused)]
        pub cancellation_token: CancellationToken,
        #[allow(unused)]
        pub hot_reload_schema_path: Utf8PathBuf,
        pub env: HashMap<String, String>,
    }
}

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;
    use semver::Version;

    use super::{RouterAddress, RunRouter, RunRouterConfig, state};
    use crate::{
        command::{
            dev::router::binary::RouterBinary,
            install::{PluginLevel, PluginProvenance, PluginSource},
        },
        utils::effect::read_file::FsReadFile,
    };

    async fn test_run_router() -> RunRouter<state::Run> {
        let config = RunRouterConfig::default()
            .with_address(RouterAddress::default())
            .with_config(&FsReadFile::default(), None)
            .await
            .expect("building a default router config with no file to read should not fail");
        RunRouter {
            state: state::Run {
                binary: RouterBinary::new(
                    Utf8PathBuf::from("/fake/path"),
                    PluginProvenance::new(
                        "router",
                        Version::parse("1.0.0").unwrap(),
                        PluginSource::Installed,
                        PluginLevel::Global,
                        Utf8PathBuf::from("/fake/path"),
                    ),
                ),
                config,
                config_path: None,
                remote_config: None,
            },
        }
    }

    #[tokio::test]
    async fn graph_ref_reaches_router_via_ambient_env_without_the_flag() {
        // A bare APOLLO_GRAPH_REF env var (no --graph-ref flag, so no RemoteRouterConfig) still
        // reaches the router via inherited environment -- it must count as a usable graph ref.
        let run_router = test_run_router().await;
        assert!(run_router.has_usable_graph_ref(true));
    }

    #[tokio::test]
    async fn no_usable_graph_ref_when_neither_source_is_present() {
        let run_router = test_run_router().await;
        assert!(!run_router.has_usable_graph_ref(false));
    }

    // FR90: a profile-resolved graph ref is never a real env var, so
    // without `--graph-ref` resolving a `RemoteRouterConfig`,
    // `auth_env` must insert it into the router's own env map explicitly
    // rather than relying on ambient inheritance to carry it.
    #[tokio::test]
    async fn a_resolved_graph_ref_is_inserted_into_the_router_env_without_a_remote_config() {
        let run_router = test_run_router().await;

        let auth_env = run_router.auth_env(
            crate::options::ProfileOpt::default(),
            None,
            None,
            Some("my-graph@staging".to_string()),
        );

        assert_eq!(
            auth_env.env.get("APOLLO_GRAPH_REF"),
            Some(&"my-graph@staging".to_string())
        );
    }

    #[tokio::test]
    async fn no_graph_ref_setting_means_nothing_is_inserted_into_the_router_env() {
        let run_router = test_run_router().await;

        let auth_env = run_router.auth_env(crate::options::ProfileOpt::default(), None, None, None);

        assert_eq!(auth_env.env.get("APOLLO_GRAPH_REF"), None);
    }

    #[rstest::rstest]
    #[case::no_key(None)]
    #[case::empty_key(Some(""))]
    #[case::router_key(Some("router-only-key"))]
    #[tokio::test]
    async fn external_auth_router_environment_uses_only_the_explicit_environment_key(
        #[case] key: Option<&str>,
    ) {
        use std::collections::HashMap;

        use speculoos::prelude::*;

        let run_router = test_run_router().await;
        let auth_env = run_router
            .external_auth_env(key.map(str::to_string), Some("example@current".to_string()));
        let mut expected = HashMap::from([
            ("APOLLO_ROVER".to_string(), "true".to_string()),
            (
                "APOLLO_GRAPH_REF".to_string(),
                "example@current".to_string(),
            ),
        ]);
        if let Some(key) = key.filter(|key| !key.is_empty()) {
            expected.insert("APOLLO_KEY".to_string(), key.to_string());
        }

        assert_that!(auth_env.env).is_equal_to(expected);
        assert_that!(auth_env.credential_warning_emitted).is_false();
    }

    const EXTERNAL_NOTICE: &str = "Running without GraphOS credentials. The access token file authenticates Rover, not the router. GraphOS Router Enterprise features and @connect are disabled. Set APOLLO_KEY to a graph API key, or pass --license, to enable them.";
    const STORED_NOTICE: &str = "Running without GraphOS credentials. GraphOS Router Enterprise features and @connect are disabled. Pass --graph-ref, set APOLLO_KEY/APOLLO_GRAPH_REF, or pass --license to enable them.";

    #[rstest::rstest]
    #[case::graph_ref_without_key(true, None, false, true, Some(EXTERNAL_NOTICE))]
    #[case::no_graph_ref_or_key(false, None, false, true, Some(EXTERNAL_NOTICE))]
    #[case::no_graph_ref_with_key_or_stored_mode(false, None, false, false, Some(STORED_NOTICE))]
    #[case::offline_license(true, Some("router-license"), false, true, None)]
    #[case::earlier_warning(true, None, true, true, None)]
    #[case::router_key_and_graph_ref(true, None, false, false, None)]
    #[tokio::test]
    async fn external_auth_reports_credential_free_without_a_router_key(
        #[case] graph_ref: bool,
        #[case] license: Option<&str>,
        #[case] already_warned: bool,
        #[case] without_key: bool,
        #[case] expected_notice: Option<&str>,
    ) {
        use speculoos::prelude::*;

        let run_router = test_run_router().await;
        let capture = rover_print::print::testing::TerminalCapture::new(false);

        run_router.notify_if_credential_free(
            graph_ref,
            &license.map(Utf8PathBuf::from),
            already_warned,
            without_key,
            &capture,
        );

        let expected: Vec<String> = expected_notice
            .map(|notice| format!("==> {notice}"))
            .into_iter()
            .collect();
        assert_that!(capture.lines()).is_equal_to(expected);
    }
}
