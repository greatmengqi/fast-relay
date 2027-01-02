#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use clap::Parser as _;
use pretty_assertions::assert_eq;

use super::*;

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("fast-relay").chain(args.iter().copied()))
}

#[test]
fn an_explicit_cell_wins_over_a_director_from_the_environment() {
    let target = host_target(
        Some("ws://cell.example"),
        None,
        Some("http://director.example"),
    )
    .unwrap();
    assert_eq!(
        target,
        HostTarget::Cell {
            ws_url: "ws://cell.example".into()
        }
    );
    assert_eq!(
        host_target(Some("ws://cell.example"), None, None).unwrap(),
        HostTarget::Cell {
            ws_url: "ws://cell.example".into()
        }
    );
}

#[test]
fn a_cell_and_a_director_both_on_the_command_line_are_refused() {
    for env in [None, Some("http://other.example")] {
        let error = host_target(
            Some("ws://cell.example"),
            Some("http://director.example"),
            env,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("--cell and --director-url cannot be used together"),
            "{error}"
        );
    }
}

#[test]
fn without_a_cell_the_director_comes_from_the_flag_then_the_environment() {
    let director = |url: &str| HostTarget::Director { url: url.into() };
    assert_eq!(
        host_target(
            None,
            Some("http://flag.example"),
            Some("http://env.example")
        )
        .unwrap(),
        director("http://flag.example")
    );
    assert_eq!(
        host_target(None, None, Some("http://env.example")).unwrap(),
        director("http://env.example")
    );
    assert!(
        host_target(None, None, None)
            .unwrap_err()
            .to_string()
            .contains("FAST_RELAY_DIRECTOR")
    );

    assert_eq!(
        director_url(Some("http://flag.example/"), Some("http://env.example")).unwrap(),
        "http://flag.example"
    );
    assert_eq!(
        director_url(None, Some("http://env.example")).unwrap(),
        "http://env.example"
    );
    assert!(director_url(None, None).is_err());
}

#[test]
fn serve_has_one_flag_per_setting_of_the_configuration() {
    let cli = parse(&[
        "serve",
        "--config",
        "relay.toml",
        "--role",
        "cell",
        "--listen-addr",
        "0.0.0.0:9000",
        "--tls-cert-path",
        "cert.pem",
        "--rate-limit-enabled",
        "false",
    ])
    .unwrap();
    let Command::Serve(flags) = cli.command else {
        panic!("not serve")
    };
    assert_eq!(flags.config, Some("relay.toml".into()));
    assert_eq!(
        flags.values,
        [
            ("role", "cell".to_owned()),
            ("listen_addr", "0.0.0.0:9000".to_owned()),
            ("rate_limit_enabled", "false".to_owned()),
            ("tls_cert_path", "cert.pem".to_owned())
        ]
    );
    // Every documented setting is a flag, spelled with dashes.
    for setting in relay_core::setting_docs() {
        let flag = format!("--{}", setting.name.replace('_', "-"));
        let cli = parse(&["config", "validate", &flag, "x"])
            .unwrap_or_else(|error| panic!("{flag}: {error}"));
        let Command::Config {
            command: ConfigCommand::Validate(flags),
        } = cli.command
        else {
            panic!("not config validate")
        };
        assert_eq!(flags.values, [(setting.name, "x".to_owned())]);
    }
    assert!(parse(&["serve", "--no-such-setting", "1"]).is_err());
    assert!(matches!(
        parse(&["config", "example"]).unwrap().command,
        Command::Config {
            command: ConfigCommand::Example
        }
    ));
}

#[test]
fn a_host_credential_lives_thirty_days_by_default_and_session_credentials_an_hour() {
    assert_eq!(IssueScope::HostBase.default_ttl_secs(), 30 * 24 * 3_600);
    assert_eq!(IssueScope::Client.default_ttl_secs(), 3_600);
    assert_eq!(IssueScope::Admin.default_ttl_secs(), 3_600);
    let cli = parse(&[
        "token",
        "issue",
        "--scope",
        "host-base",
        "--endpoint",
        "ep-1",
    ])
    .unwrap();
    let Command::Token {
        command: TokenCommand::Issue(issue),
    } = cli.command
    else {
        panic!("not token issue")
    };
    assert_eq!(
        (issue.scope, issue.ttl_secs, issue.endpoint.as_deref()),
        (IssueScope::HostBase, None, Some("ep-1"))
    );
    assert!(
        parse(&["token", "issue", "--scope", "host"]).is_err(),
        "the old scope name was accepted"
    );
}

#[test]
fn a_credential_is_revoked_by_presenting_it_or_by_its_id_and_expiry() {
    assert!(parse(&["token", "revoke", "--token", "a.b.c"]).is_ok());
    assert!(
        parse(&[
            "token",
            "revoke",
            "--jti",
            "tok-1",
            "--expires-at-unix-secs",
            "99"
        ])
        .is_ok()
    );
    assert!(parse(&["token", "revoke"]).is_err());
    assert!(parse(&["token", "revoke", "--jti", "tok-1"]).is_err());
    assert!(
        parse(&[
            "token",
            "revoke",
            "--token",
            "a.b.c",
            "--jti",
            "tok-1",
            "--expires-at-unix-secs",
            "99"
        ])
        .is_err()
    );
}

#[test]
fn the_tunnel_commands_read_their_addresses_and_options() {
    let cli = parse(&[
        "expose",
        "--endpoint",
        "ep-1",
        "--token",
        "t",
        "--target",
        "127.0.0.1:22",
        "--cell",
        "ws://cell.example",
    ])
    .unwrap();
    let Command::Expose(expose) = cli.command else {
        panic!("not expose")
    };
    assert_eq!(
        (
            expose.target.port(),
            expose.cell.as_deref(),
            cli.client.director_url
        ),
        (22, Some("ws://cell.example"), None)
    );

    let cli = parse(&[
        "--director",
        "http://director.example",
        "dial",
        "--endpoint",
        "ep-1",
        "--token",
        "t",
        "--listen",
        "127.0.0.1:0",
        "--mux",
    ])
    .unwrap();
    assert_eq!(
        cli.client.director_url.as_deref(),
        Some("http://director.example")
    );
    let Command::Dial(dial) = cli.command else {
        panic!("not dial")
    };
    assert!(dial.mux && dial.host_pubkey.is_none());
    assert!(
        parse(&[
            "expose",
            "--endpoint",
            "ep-1",
            "--token",
            "t",
            "--target",
            "not-an-address"
        ])
        .is_err()
    );

    let cli = parse(&["cell", "drain", "cell-1", "--grace-ms", "5000"]).unwrap();
    let Command::Cell {
        command: CellCommand::Drain(drain),
    } = cli.command
    else {
        panic!("not cell drain")
    };
    assert_eq!(
        (drain.cell_id.as_str(), drain.grace_ms),
        ("cell-1", Some(5_000))
    );
    assert!(matches!(
        parse(&["cell", "undrain", "cell-1"]).unwrap().command,
        Command::Cell {
            command: CellCommand::Undrain(_)
        }
    ));
}
