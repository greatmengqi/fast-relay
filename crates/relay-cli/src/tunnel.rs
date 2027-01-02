//! `expose` and `dial`: TCP through the relay.

use std::sync::Arc;

use anyhow::Context as _;
use relay_proto::DeviceRole;
use relay_sdk::{
    ClientConfig, ClientDialer, HostAgent, HostConfig, HostIdentity, HostIdentityPin, HostTarget,
    MuxConfig, ProfileSession, ProfileStore, TerminationReason, bridge_secure_tcp,
    forward_tcp_over_mux, serve_splice_to_tcp,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::admin::{REQUEST_TIMEOUT, read_ca};
use crate::args::{ClientArgs, DIRECTOR_VAR, DialArgs, ExposeArgs, director_url, host_target};

fn cancel_on_interrupt() -> CancellationToken {
    let cancel = CancellationToken::new();
    let interrupted = cancel.clone();
    tokio::spawn(async move {
        match tokio::signal::ctrl_c().await {
            Ok(()) => tracing::info!("interrupted"),
            Err(error) => tracing::error!(error = %error, "cannot listen for the interrupt signal"),
        }
        interrupted.cancel();
    });
    cancel
}

fn open_profile(
    name: Option<&str>,
    ca: Option<&[u8]>,
) -> anyhow::Result<Option<Arc<ProfileSession>>> {
    match name {
        Some(name) => Ok(Some(ProfileSession::open(
            ProfileStore::user_default()?,
            name,
            REQUEST_TIMEOUT,
            ca,
        )?)),
        None => Ok(None),
    }
}

fn static_token(
    token: Option<&str>,
    profile: Option<&Arc<ProfileSession>>,
) -> anyhow::Result<String> {
    match (token, profile) {
        (Some(_), Some(_)) => anyhow::bail!("--token and --profile cannot be used together"),
        (Some(token), None) => Ok(token.to_owned()),
        (None, Some(_)) => Ok(String::new()),
        (None, None) => anyhow::bail!("name a credential with --token or --profile"),
    }
}

fn expose_target(
    client: &ClientArgs,
    args: &ExposeArgs,
    profile: Option<&Arc<ProfileSession>>,
) -> anyhow::Result<HostTarget> {
    let director_env = std::env::var(DIRECTOR_VAR).ok();
    let Some(profile) = profile else {
        return host_target(
            args.cell.as_deref(),
            client.director_url.as_deref(),
            director_env.as_deref(),
        );
    };
    if args.cell.is_some() {
        anyhow::bail!("--profile cannot be combined with --cell");
    }
    if let Some(url) = client.director_url.as_deref().or(director_env.as_deref()) {
        profile.ensure_matches(DeviceRole::Host, &args.endpoint, url)?;
    }
    Ok(HostTarget::Director {
        url: profile.director_url().to_owned(),
    })
}

pub(crate) async fn expose(client: &ClientArgs, args: ExposeArgs) -> anyhow::Result<()> {
    let ca = read_ca(client)?;
    let profile = open_profile(args.profile.as_deref(), ca.as_deref())?;
    let token = static_token(args.token.as_deref(), profile.as_ref())?;
    let target = expose_target(client, &args, profile.as_ref())?;
    let identity = HostIdentity::load_or_create(&args.identity)
        .with_context(|| format!("host identity {}", args.identity.display()))?;
    let public_key = identity.public_key_hex();
    let mut config = match target {
        HostTarget::Cell { ws_url } => HostConfig::direct(ws_url, &args.endpoint, token, identity),
        HostTarget::Director { url } => HostConfig::assigned(url, &args.endpoint, token, identity),
    };
    if let Some(profile) = &profile {
        config = config.with_profile(profile.clone());
    }
    let config = match ca {
        Some(pem) => config.with_ca_cert_pem(pem),
        None => config,
    };
    let mux = MuxConfig::default().with_max_concurrent_streams(args.max_streams);
    let mut host = HostAgent::start(config)
        .await
        .context("could not register the host")?;
    // Dialers pin this key; printing it on stdout lets a script capture it.
    println!("{public_key}");
    tracing::info!(endpoint = %args.endpoint, target = %args.target, cell = ?host.current_cell_id(), host_public_key = %public_key, "exposing");

    let cancel = cancel_on_interrupt();
    let splices = TaskTracker::new();
    let terminated = host.wait_terminated();
    tokio::pin!(terminated);
    let reason = loop {
        tokio::select! {
            () = cancel.cancelled() => break TerminationReason::Shutdown,
            reason = &mut terminated => break reason,
            splice = host.accept() => {
                let Some(splice) = splice else { continue };
                let (target, cancel) = (args.target, cancel.clone());
                splices.spawn(async move {
                    let splice_id = splice.splice_id.clone();
                    if let Err(error) = serve_splice_to_tcp(splice, target, mux, cancel).await {
                        tracing::warn!(splice_id, error = %error, "splice ended with an error");
                    }
                });
            }
        }
    };
    cancel.cancel();
    host.shutdown().await;
    splices.close();
    splices.wait().await;
    match reason {
        TerminationReason::Shutdown => Ok(()),
        // A supervisor must see this as a failure: the host is not coming back on its own.
        reason @ (TerminationReason::CredentialRefused { .. }
        | TerminationReason::Rejected { .. }
        | TerminationReason::Failed { .. }) => {
            Err(anyhow::anyhow!("the host stopped for good: {reason}"))
        }
    }
}

fn pin(host_pubkey: Option<&str>) -> anyhow::Result<HostIdentityPin> {
    match host_pubkey {
        Some(key) => Ok(HostIdentityPin::from_hex(key).context("--host-pubkey")?),
        None => {
            tracing::warn!(
                "no --host-pubkey given: any host key is accepted, so the relay could stand in for the host. Pin the key `expose` printed."
            );
            Ok(HostIdentityPin::Unpinned)
        }
    }
}

async fn dial_raw(
    dialer: &ClientDialer,
    listener: &TcpListener,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    let connections = TaskTracker::new();
    let ended = loop {
        let accepted = tokio::select! {
            () = cancel.cancelled() => break Ok(()),
            accepted = listener.accept() => accepted,
        };
        let (tcp, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => break Err(error.into()),
        };
        let dialer = dialer.clone();
        connections.spawn(async move {
            match dialer.connect().await {
                Ok(stream) => {
                    if let Err(error) = bridge_secure_tcp(stream, tcp).await {
                        tracing::debug!(%peer, error = %error, "connection ended with an error");
                    }
                }
                Err(error) => tracing::warn!(%peer, error = %error, "could not reach the endpoint"),
            }
        });
    };
    connections.close();
    connections.wait().await;
    ended
}

/// One multiplexed splice at a time; a new one is opened when it ends.
async fn dial_mux(
    dialer: &ClientDialer,
    listener: &TcpListener,
    mux: MuxConfig,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    let mut first = true;
    while !cancel.is_cancelled() {
        let session = tokio::select! {
            () = cancel.cancelled() => return Ok(()),
            session = dialer.connect_mux(mux) => session,
        };
        let session = match session {
            Ok(session) => session,
            // The first failure is the command's failure; later ones are an outage to wait out.
            Err(error) if first => return Err(error).context("could not reach the endpoint"),
            Err(error) => {
                tracing::warn!(error = %error, "could not reach the endpoint; trying again");
                tokio::select! {
                    () = cancel.cancelled() => return Ok(()),
                    () = tokio::time::sleep(std::time::Duration::from_secs(1)) => continue,
                }
            }
        };
        first = false;
        forward_tcp_over_mux(listener, &session, cancel).await?;
        session.close().await;
        if !cancel.is_cancelled() {
            tracing::warn!("the multiplexed splice ended; opening another");
        }
    }
    Ok(())
}

fn dial_director(
    client: &ClientArgs,
    args: &DialArgs,
    profile: Option<&Arc<ProfileSession>>,
) -> anyhow::Result<String> {
    let Some(profile) = profile else {
        return director_url(
            client.director_url.as_deref(),
            std::env::var(DIRECTOR_VAR).ok().as_deref(),
        );
    };
    let configured = client
        .director_url
        .clone()
        .or_else(|| std::env::var(DIRECTOR_VAR).ok());
    if let Some(url) = configured.as_deref() {
        profile.ensure_matches(DeviceRole::Client, &args.endpoint, url)?;
    }
    Ok(profile.director_url().to_owned())
}

fn dial_pin(
    host_pubkey: Option<&str>,
    profile: Option<&Arc<ProfileSession>>,
) -> anyhow::Result<HostIdentityPin> {
    let Some(profile) = profile else {
        return pin(host_pubkey);
    };
    let profile_pin = profile.host_pin();
    if !matches!(&profile_pin, HostIdentityPin::Pinned(_)) {
        anyhow::bail!("profile has no pinned host public key");
    }
    if let Some(pubkey) = host_pubkey {
        let supplied = HostIdentityPin::from_hex(pubkey).context("--host-pubkey")?;
        if supplied != profile_pin {
            anyhow::bail!("--host-pubkey does not match the profile's pinned host public key");
        }
    }
    Ok(profile_pin)
}

pub(crate) async fn dial(client: &ClientArgs, args: DialArgs) -> anyhow::Result<()> {
    let ca = read_ca(client)?;
    let profile = open_profile(args.profile.as_deref(), ca.as_deref())?;
    let token = static_token(args.token.as_deref(), profile.as_ref())?;
    let director = dial_director(client, &args, profile.as_ref())?;
    let host_pin = dial_pin(args.host_pubkey.as_deref(), profile.as_ref())?;
    let mut config = ClientConfig::new(director, &args.endpoint, token, host_pin);
    if let Some(profile) = &profile {
        config = config.with_profile(profile.clone());
    }
    let config = match ca {
        Some(pem) => config.with_ca_cert_pem(pem),
        None => config,
    };
    let dialer = ClientDialer::new(config)?;
    let listener = TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("cannot listen on {}", args.listen))?;
    // The bound address on stdout: with port 0 a script learns which port was picked.
    println!("{}", listener.local_addr()?);
    tracing::info!(endpoint = %args.endpoint, listen = %listener.local_addr()?, mux = args.mux, "dialing");
    let cancel = cancel_on_interrupt();
    if args.mux {
        dial_mux(
            &dialer,
            &listener,
            MuxConfig::default().with_max_concurrent_streams(args.max_streams),
            &cancel,
        )
        .await
    } else {
        dial_raw(&dialer, &listener, &cancel).await
    }
}
