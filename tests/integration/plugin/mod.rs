#[cfg(not(target_env = "musl"))]
mod batch;
#[cfg(not(target_env = "musl"))]
mod declare;
#[cfg(not(target_env = "musl"))]
mod from_lockfile;
#[cfg(not(target_env = "musl"))]
mod install;
#[cfg(not(target_env = "musl"))]
mod levels;
#[cfg(not(target_env = "musl"))]
mod list;
#[cfg(not(target_env = "musl"))]
mod lockfile;
mod manifest;
#[cfg(not(target_env = "musl"))]
mod no_save;
#[cfg(not(target_env = "musl"))]
mod offline;
#[cfg(not(target_env = "musl"))]
mod opt_in;
#[cfg(not(target_env = "musl"))]
mod precedence;
#[cfg(not(target_env = "musl"))]
mod reproducible;
#[cfg(not(target_env = "musl"))]
mod resolve;
#[cfg(not(target_env = "musl"))]
mod spellings;
#[cfg(not(target_env = "musl"))]
mod uninstall;
