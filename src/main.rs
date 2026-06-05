mod config;
mod handler;
mod proxy;
mod server;
mod tls;

use clap::Parser;

#[derive(Parser)]
#[command(name = "warpgate", about = "A high-performance web server with automatic HTTPS")]
struct Cli {
    #[arg(short, long, default_value = "warpgate.toml")]
    config: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("Failed to install rustls crypto provider");

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing::Level::INFO.into())
                .from_env_lossy(),
        )
        .init();

    let cli = Cli::parse();
    let config = config::Config::load(&cli.config)?;

    tracing::info!("Starting warpgate web server...");
    server::run(config).await?;

    Ok(())
}
