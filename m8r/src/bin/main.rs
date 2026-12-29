use std::process::ExitCode;

use loco_rs::cli;
use m8r::app::App;
use migration::Migrator;

/// What fails says why in plain words, for the person who ran the command, and not as Rust
/// prints an error value.
#[tokio::main]
async fn main() -> ExitCode {
    let Err(err) = cli::main::<App, Migrator>().await else {
        return ExitCode::SUCCESS;
    };
    eprintln!("m8r: {err}");
    ExitCode::FAILURE
}
