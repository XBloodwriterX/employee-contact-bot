use tracing::error;
use tracing_subscriber::EnvFilter;

use employee_contact_bot::config::Config;
use employee_contact_bot::server;

#[tokio::main]
async fn main() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("employee_contact_bot=info,axum=info,teloxide=info"));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .init();

    let config = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(%err, "failed to load configuration");
            std::process::exit(1);
        }
    };

    if let Err(err) = server::run(config).await {
        error!(%err, "server exited with error");
        std::process::exit(1);
    }
}
