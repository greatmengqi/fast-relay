//! `fast-relay`: run a Director or Cell, operate a deployment, and expose or
//! dial endpoints from the command line.

mod admin;
mod args;
mod serve;
mod tunnel;

use std::process::ExitCode;

use clap::Parser as _;

use crate::args::{
    CellCommand, Cli, Command, ConfigCommand, KeygenCommand, LogFormat, TokenCommand,
};

/// Environment variable holding the log filter (for example `info,relay_core=debug`).
const LOG_FILTER_VAR: &str = "FAST_RELAY_LOG";

fn init_tracing(format: LogFormat) -> anyhow::Result<()> {
    let filter = match std::env::var(LOG_FILTER_VAR) {
        Ok(directives) => tracing_subscriber::EnvFilter::try_new(&directives).map_err(|error| {
            anyhow::anyhow!("{LOG_FILTER_VAR}={directives:?} is not a valid log filter: {error}")
        })?,
        Err(std::env::VarError::NotPresent) => tracing_subscriber::EnvFilter::new("info"),
        Err(error @ std::env::VarError::NotUnicode(_)) => {
            anyhow::bail!("{LOG_FILTER_VAR}: {error}")
        }
    };
    // Logs go to stderr: stdout carries what a command was asked to print.
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match format {
        LogFormat::Text => builder.init(),
        LogFormat::Json => builder.json().init(),
    }
    Ok(())
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let client = &cli.client;
    match cli.command {
        Command::Serve(settings) => serve::serve(&settings).await,
        Command::Config { command } => match command {
            ConfigCommand::Validate(settings) => serve::validate(&settings),
            ConfigCommand::Example => serve::example(),
        },
        Command::Status => admin::status(client).await,
        Command::Revoke(revoke) => admin::revoke(client, revoke).await,
        Command::Cell { command } => match command {
            CellCommand::Drain(drain) => admin::drain(client, &drain).await,
            CellCommand::Undrain(cell) => admin::undrain(client, &cell).await,
        },
        Command::Token { command } => match command {
            TokenCommand::Issue(issue) => admin::issue_token(&issue),
            TokenCommand::Revoke(revoke) => admin::revoke_token(client, &revoke).await,
        },
        Command::Keygen { command } => match command {
            KeygenCommand::SigningKey(out) => admin::generate_signing_key(&out),
            KeygenCommand::HostIdentity(out) => admin::generate_host_identity(&out),
        },
        Command::Expose(expose) => tunnel::expose(client, expose).await,
        Command::Dial(dial) => tunnel::dial(client, dial).await,
        Command::GenerateTs(generate) => {
            relay_proto::export_typescript(&generate.out)?;
            tracing::info!(out = %generate.out.display(), "wrote TypeScript bindings");
            Ok(())
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(error) = init_tracing(cli.log_format) {
        eprintln!("error: {error:#}");
        return ExitCode::FAILURE;
    }
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // The one place a failure is reported; nothing below prints and exits on its own.
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
