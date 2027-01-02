//! `serve` and `config`: one configuration, resolved the same way for both.

use anyhow::Context as _;
use relay_core::{ConfigLayer, ServerConfig, example_toml, start_server};

use crate::args::SettingFlags;

/// Resolves the configuration `serve` runs with: command line over
/// `FAST_RELAY_*` environment over the TOML file over the defaults.
pub(crate) fn resolve(
    flags: &SettingFlags,
    env: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<ServerConfig> {
    let file = match &flags.config {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("cannot read config file {}", path.display()))?;
            ConfigLayer::from_toml(&text)
                .with_context(|| format!("config file {}", path.display()))?
        }
        None => ConfigLayer::default(),
    };
    let environment = ConfigLayer::from_env(env)?;
    let command_line = ConfigLayer::from_flags(|setting| {
        flags
            .values
            .iter()
            .find(|(name, _)| *name == setting)
            .map(|(_, value)| value.clone())
    })?;
    Ok(ServerConfig::from_layers([
        file,
        environment,
        command_line,
    ])?)
}

fn process_env(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        // Left for the parser to reject with the variable's name, instead of being skipped.
        Err(std::env::VarError::NotUnicode(raw)) => Some(raw.to_string_lossy().into_owned()),
    }
}

/// What a validated configuration amounts to, without any secret.
fn summary(config: &ServerConfig) -> anyhow::Result<String> {
    let database = match config.redacted_database_url() {
        Some(url) => url,
        None => config
            .database_target()?
            .is_shared()
            .then(String::new)
            .unwrap_or_else(|| {
                config
                    .data_dir
                    .join("fast-relay.sqlite")
                    .display()
                    .to_string()
            }),
    };
    let tls = if config.tls_cert_path.is_some() {
        "on"
    } else {
        "off"
    };
    Ok(format!(
        "role={} listen_addr={} database={database} tls={tls} cell_id={}",
        config.role, config.listen_addr, config.cell_id
    ))
}

pub(crate) fn validate(flags: &SettingFlags) -> anyhow::Result<()> {
    let config = resolve(flags, process_env)?;
    println!("configuration is valid: {}", summary(&config)?);
    Ok(())
}

pub(crate) fn example() -> anyhow::Result<()> {
    print!("{}", example_toml());
    Ok(())
}

async fn shutdown_signal() {
    let interrupted = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminated) => {
                tokio::select! {
                    result = interrupted => report(result),
                    _ = terminated.recv() => {}
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "cannot listen for SIGTERM; only Ctrl-C stops the server");
                report(interrupted.await);
            }
        }
    }
    #[cfg(not(unix))]
    report(interrupted.await);
}

fn report(result: std::io::Result<()>) {
    if let Err(error) = result {
        tracing::error!(error = %error, "cannot listen for the interrupt signal");
    }
}

pub(crate) async fn serve(flags: &SettingFlags) -> anyhow::Result<()> {
    let config = resolve(flags, process_env)?;
    tracing::info!(config = %summary(&config)?, "starting");
    let server = start_server(config).await?;
    tracing::info!(role = %server.role, http = %server.http_url, ws = %server.ws_url, "listening");
    shutdown_signal().await;
    tracing::info!("shutting down");
    server.shutdown().await;
    Ok(())
}

#[cfg(test)]
#[path = "test/serve.rs"]
mod tests;
