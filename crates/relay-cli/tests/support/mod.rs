#![allow(dead_code)]

use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};

pub const BIN: &str = env!("CARGO_BIN_EXE_fast-relay");

pub fn run_cli(args: &[&str]) -> Value {
    let output = Command::new(BIN)
        .args(args)
        .output()
        .expect("spawn fast-relay");
    assert!(
        output.status.success(),
        "fast-relay {args:?} failed with {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cli stdout must be JSON")
}

pub fn free_port() -> u16 {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    listener.local_addr().expect("local addr").port()
}

pub fn spawn_cli(args: &[&str]) -> Child {
    Command::new(BIN)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fast-relay")
}

pub async fn wait_for_http(url: &str, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    let client = reqwest::Client::new();
    loop {
        if let Ok(response) = client.get(url).send().await
            && response.status().is_success()
        {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn wait_for_tcp(addr: SocketAddr, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if TcpStream::connect(addr).await.is_ok() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub struct ChildGuard(Child);

impl ChildGuard {
    pub fn new(child: Child) -> Self {
        Self(child)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Err(err) = self.0.kill() {
            eprintln!("failed to kill child process: {err}");
        }
        if let Err(err) = self.0.wait() {
            eprintln!("failed to wait for child process: {err}");
        }
    }
}

pub async fn start_echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
    let addr = listener.local_addr().expect("echo addr");
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let (mut reader, mut writer) = socket.into_split();
                if let Err(err) = tokio::io::copy(&mut reader, &mut writer).await {
                    eprintln!("echo copy failed: {err}");
                }
            });
        }
    });
    addr
}
