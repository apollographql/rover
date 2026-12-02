use robot_panic::setup_panic;
use rover::cli::Rover;

/// The stack a command runs on.
///
/// The operating system sizes the process's main thread: 8 MiB on Linux and macOS, but 1 MiB on
/// Windows. Running commands on the main thread left Windows with an eighth of the stack, close to
/// overflowing in unoptimized builds. A thread of Rover's own gets the same stack everywhere.
const COMMAND_STACK_SIZE: usize = 8 * 1024 * 1024;

#[calm_io::pipefail]
fn main() -> Result<_, std::io::Error> {
    setup_panic!(Metadata {
        name: rover::PKG_NAME.into(),
        version: rover::PKG_VERSION.into(),
        authors: rover::PKG_AUTHORS.into(),
        homepage: rover::PKG_HOMEPAGE.into(),
        repository: rover::PKG_REPOSITORY.into()
    });

    // After the hook that prints panics, so a panic is also remembered for telemetry.
    rover::utils::lifecycle::observe_panics();

    let command = std::thread::Builder::new()
        // Panic messages keep naming the thread they always have.
        .name("main".to_string())
        .stack_size(COMMAND_STACK_SIZE)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map(|runtime| runtime.block_on(Rover::run_from_args()))
        })?;
    command
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
