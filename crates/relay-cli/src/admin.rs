//! Operator commands: what is asked of a Director, and key and token handling.

use std::time::Duration;

use anyhow::Context as _;
use relay_core::TokenAuthority;
use relay_core::auth::{generate_signing_key_pem, write_private_file};
use relay_proto::{
    AdminStatusResponse, CapabilityClaims, DrainRequest, DrainResponse, ErrorResponse,
    RevokeRequest, RevokeResponse, TokenRevokeRequest, TokenRevokeResponse, TokenScope, headers,
};
use relay_sdk::HostIdentity;

use crate::args::{
    CellArgs, CellDrainArgs, ClientArgs, DIRECTOR_VAR, IssueScope, OutArgs, RevokeArgs,
    TokenIssueArgs, TokenRevokeArgs, director_url,
};

/// Bound on one operator request.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A Director an operator command talks to.
pub(crate) struct Director {
    base_url: String,
    http: reqwest::Client,
    admin_token: Option<String>,
    admin_secret: Option<String>,
}

pub(crate) fn read_ca(client: &ClientArgs) -> anyhow::Result<Option<Vec<u8>>> {
    client
        .ca_cert
        .as_ref()
        .map(|path| std::fs::read(path).with_context(|| format!("cannot read {}", path.display())))
        .transpose()
}

pub(crate) fn http_client(client: &ClientArgs) -> anyhow::Result<reqwest::Client> {
    relay_sdk::init_crypto_provider();
    let mut builder = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(pem) = read_ca(client)? {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject as _;
        let certificates = CertificateDer::pem_slice_iter(&pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| anyhow::anyhow!("--ca-cert: {error}"))?;
        // A bundle without a certificate would otherwise be ignored without a word.
        if certificates.is_empty() {
            anyhow::bail!("--ca-cert: the file contains no certificate");
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(reqwest::Certificate::from_der(&certificate)?);
        }
    }
    Ok(builder.build()?)
}

pub(crate) async fn response_json<R: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> anyhow::Result<R> {
    let status = response.status();
    if status.is_success() {
        return response
            .json()
            .await
            .context("the Director's answer could not be read");
    }
    let body = response
        .text()
        .await
        .unwrap_or_else(|error| format!("unreadable error body: {error}"));
    match serde_json::from_str::<ErrorResponse>(&body) {
        Ok(error) => anyhow::bail!(
            "the Director answered {status}: {} ({})",
            error.message,
            error.error
        ),
        Err(_) => anyhow::bail!("the Director answered {status}: {body}"),
    }
}

impl Director {
    pub(crate) fn new(client: &ClientArgs) -> anyhow::Result<Self> {
        let base_url = director_url(
            client.director_url.as_deref(),
            std::env::var(DIRECTOR_VAR).ok().as_deref(),
        )?;
        if client.admin_token.is_none() && client.admin_secret.is_none() {
            anyhow::bail!("an admin credential is required: --admin-token or --admin-secret");
        }
        let http = http_client(client)?;
        Ok(Self {
            base_url,
            http,
            admin_token: client.admin_token.clone(),
            admin_secret: client.admin_secret.clone(),
        })
    }

    async fn send<R: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> anyhow::Result<R> {
        let request = match (&self.admin_token, &self.admin_secret) {
            (Some(token), _) => request.bearer_auth(token),
            (None, Some(secret)) => request.header(headers::ADMIN_SECRET, secret),
            (None, None) => request,
        };
        let response = request
            .send()
            .await
            .with_context(|| format!("cannot reach the Director at {}", self.base_url))?;
        response_json(response).await
    }

    pub(crate) async fn get<R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> anyhow::Result<R> {
        self.send(self.http.get(format!("{}{path}", self.base_url)))
            .await
    }

    pub(crate) async fn post<B: serde::Serialize + Sync, R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> anyhow::Result<R> {
        self.send(
            self.http
                .post(format!("{}{path}", self.base_url))
                .json(body),
        )
        .await
    }
}

pub(crate) fn print_json<T: serde::Serialize>(value: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

pub(crate) async fn status(client: &ClientArgs) -> anyhow::Result<()> {
    print_json(
        &Director::new(client)?
            .get::<AdminStatusResponse>("/v1/admin/status")
            .await?,
    )
}

pub(crate) async fn revoke(client: &ClientArgs, args: RevokeArgs) -> anyhow::Result<()> {
    let request = RevokeRequest {
        endpoint_id: args.endpoint,
        lease_id: args.lease,
        reason: args.reason,
    };
    request.validate()?;
    let answer: RevokeResponse = Director::new(client)?
        .post("/v1/admin/revoke", &request)
        .await?;
    if !answer.unconfirmed_cells.is_empty() {
        tracing::warn!(cells = ?answer.unconfirmed_cells, "these cells did not confirm; their next heartbeat applies the revocation");
    }
    print_json(&answer)
}

pub(crate) async fn drain(client: &ClientArgs, args: &CellDrainArgs) -> anyhow::Result<()> {
    relay_proto::validate_cell_id(&args.cell_id)?;
    let request = DrainRequest {
        grace_ms: args.grace_ms,
    };
    print_json(
        &Director::new(client)?
            .post::<_, DrainResponse>(&format!("/v1/admin/cells/{}/drain", args.cell_id), &request)
            .await?,
    )
}

pub(crate) async fn undrain(client: &ClientArgs, args: &CellArgs) -> anyhow::Result<()> {
    relay_proto::validate_cell_id(&args.cell_id)?;
    print_json(
        &Director::new(client)?
            .post::<_, DrainResponse>(&format!("/v1/admin/cells/{}/undrain", args.cell_id), &())
            .await?,
    )
}

fn issued_scope(scope: IssueScope, endpoint: Option<&str>) -> anyhow::Result<TokenScope> {
    let endpoint = || -> anyhow::Result<String> {
        let endpoint =
            endpoint.ok_or_else(|| anyhow::anyhow!("--endpoint is required for this scope"))?;
        relay_proto::validate_endpoint_id(endpoint)?;
        Ok(endpoint.to_owned())
    };
    match scope {
        IssueScope::Client => Ok(TokenScope::ClientConnect {
            endpoint: endpoint()?,
        }),
        IssueScope::HostBase => Ok(TokenScope::HostBase {
            endpoint: endpoint()?,
        }),
        IssueScope::Admin => Ok(TokenScope::Admin),
    }
}

pub(crate) fn issue_token(args: &TokenIssueArgs) -> anyhow::Result<()> {
    let scope = issued_scope(args.scope, args.endpoint.as_deref())?;
    let authority = TokenAuthority::load(args.signing_key_path.as_deref(), &args.data_dir, &[])?;
    let ttl_secs = args
        .ttl_secs
        .unwrap_or_else(|| args.scope.default_ttl_secs());
    if ttl_secs == 0 {
        anyhow::bail!("--ttl-secs must be greater than zero");
    }
    let (token, claims) = authority.issue(scope, &args.subject, ttl_secs)?;
    // The id is what `token revoke` needs later; it goes to stderr so stdout is the token alone.
    tracing::info!(jti = %claims.jti, expires_at_unix_secs = claims.exp, kid = authority.kid(), "issued");
    println!("{token}");
    Ok(())
}

pub(crate) async fn revoke_token(
    client: &ClientArgs,
    args: &TokenRevokeArgs,
) -> anyhow::Result<()> {
    let (jti, expires_at_unix_secs) = match (&args.token, &args.jti, args.expires_at_unix_secs) {
        (Some(token), _, _) => {
            let claims = CapabilityClaims::peek_unverified(token)
                .ok_or_else(|| anyhow::anyhow!("--token is not a fast-relay token"))?;
            (claims.jti, claims.exp)
        }
        (None, Some(jti), Some(expires)) => (jti.clone(), expires),
        (None, _, _) => anyhow::bail!(
            "name the credential with --token, or with --jti and --expires-at-unix-secs"
        ),
    };
    let request = TokenRevokeRequest {
        jti,
        expires_at_unix_secs,
        reason: args.reason.clone(),
    };
    print_json(
        &Director::new(client)?
            .post::<_, TokenRevokeResponse>("/v1/admin/tokens/revoke", &request)
            .await?,
    )
}

pub(crate) fn generate_signing_key(args: &OutArgs) -> anyhow::Result<()> {
    write_private_file(&args.out, &generate_signing_key_pem()?)
        .with_context(|| format!("cannot write {}", args.out.display()))?;
    let authority = TokenAuthority::load(Some(&args.out), std::path::Path::new("."), &[])?;
    println!("{}", authority.kid());
    Ok(())
}

pub(crate) fn generate_host_identity(args: &OutArgs) -> anyhow::Result<()> {
    if args.out.exists() {
        anyhow::bail!(
            "{} already exists; a host identity is never overwritten",
            args.out.display()
        );
    }
    let identity = HostIdentity::load_or_create(&args.out)?;
    println!("{}", identity.public_key_hex());
    Ok(())
}
