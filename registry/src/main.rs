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
    let command = std::env::args().nth(1);
    let config = Arc::new(Config::from_env()?);
    match command.as_deref() {
        Some("init") => runtime::init(config).await,
        Some("serve") => runtime::serve(config).await,
        _ => Err(RegistryError::Config(
            "usage: dns-registry <init|serve>".to_owned(),
        )),
    }
}
