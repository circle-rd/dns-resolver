use std::process::ExitCode;
use std::sync::Arc;

use registry::config::Config;
use registry::error::RegistryError;
use registry::runtime;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "dns-registry stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), RegistryError> {
    let mode = match std::env::args().skip(1).collect::<Vec<String>>().as_slice() {
        [command] if command == "init" => Mode::Init,
        [command] if command == "serve" => Mode::Serve,
        _ => {
            return Err(RegistryError::Config(
                "usage: dns-registry <init|serve>".to_owned(),
            ));
        }
    };
    let config = Arc::new(Config::from_env()?);
    match mode {
        Mode::Init => runtime::init(config).await,
        Mode::Serve => runtime::serve(config).await,
    }
}

enum Mode {
    Init,
    Serve,
}
