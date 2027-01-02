#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]
// WHY: every scenario file compiles its own copy of these fixtures and uses a different part of them.
#![allow(dead_code)]

use std::io::{BufRead as _, BufReader, Read as _};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_fast-relay");
pub const ADMIN_SECRET: &str = "cli-admin-secret";
pub const STEP: Duration = Duration::from_secs(20);

/// A `fast-relay` command with a clean `FAST_RELAY_*` environment.
pub fn fast_relay() -> Command {
    let mut command = Command::new(BIN);
    for (name, _) in std::env::vars() {
        if name.starts_with("FAST_RELAY_") {
            command.env_remove(name);
        }
    }
    command
}

pub fn run(command: &mut Command) -> Output {
    command
        .stdin(Stdio::null())
        .output()
        .expect("run fast-relay")
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Runs a command that must succeed and returns its trimmed stdout.
pub fn succeed(command: &mut Command) -> String {
    let output = run(command);
    assert!(
        output.status.success(),
        "{:?} failed: {}",
        command,
        stderr(&output)
    );
    stdout(&output).trim().to_owned()
}

/// Reserves a loopback port by binding and releasing it.
pub fn free_addr() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

pub fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < STEP, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn http_get(addr: SocketAddr, path: &str) -> Option<(u16, String)> {
    use std::io::Write as _;
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n"
    )
    .ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    let status = answer.split_whitespace().nth(1)?.parse().ok()?;
    Some((status, answer))
}

/// A child process that is killed when the test ends, whose output lines can be awaited.
pub struct Running {
    child: Child,
    stdout: mpsc::Receiver<String>,
    stderr: mpsc::Receiver<String>,
    seen_stderr: Vec<String>,
}

fn lines(reader: impl std::io::Read + Send + 'static) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    receiver
}

impl Running {
    pub fn spawn(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fast-relay");
        let stdout = lines(child.stdout.take().unwrap());
        let stderr = lines(child.stderr.take().unwrap());
        Self {
            child,
            stdout,
            stderr,
            seen_stderr: Vec::new(),
        }
    }

    /// The next line the process prints on stdout.
    pub fn stdout_line(&mut self) -> String {
        match self.stdout.recv_timeout(STEP) {
            Ok(line) => line,
            Err(_) => panic!("no stdout line; stderr so far:\n{}", self.stderr_so_far()),
        }
    }

    pub fn stderr_so_far(&mut self) -> String {
        while let Ok(line) = self.stderr.try_recv() {
            self.seen_stderr.push(line);
        }
        self.seen_stderr.join("\n")
    }

    /// Waits until a stderr line contains `needle`.
    pub fn wait_for_log(&mut self, needle: &str) {
        let started = Instant::now();
        while !self.stderr_so_far().contains(needle) {
            assert!(
                started.elapsed() < STEP,
                "never logged {needle:?}; stderr:\n{}",
                self.seen_stderr.join("\n")
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits for the process to exit on its own.
    pub fn wait_exit(&mut self) -> ExitStatus {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "the process never exited; stderr:\n{}",
                self.stderr_so_far()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    pub fn kill(&mut self) {
        if self.child.kill().is_ok() {
            self.child.wait().unwrap();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A single node started from the command line, with its data directory.
pub struct Node {
    pub process: Running,
    pub addr: SocketAddr,
    pub data_dir: PathBuf,
}

impl Node {
    pub fn http_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    /// Starts `serve` on `addr` with `data_dir` and waits until it is ready.
    pub fn start_at(addr: SocketAddr, data_dir: &Path, extra: &[&str]) -> Self {
        let mut command = fast_relay();
        command
            .args([
                "serve",
                "--listen-addr",
                &addr.to_string(),
                "--heartbeat-interval-ms",
                "50",
                "--admin-secret",
                ADMIN_SECRET,
            ])
            .arg("--data-dir")
            .arg(data_dir)
            .args(extra);
        let mut process = Running::spawn(&mut command);
        let started = Instant::now();
        loop {
            if http_get(addr, "/readyz").is_some_and(|(status, _)| status == 200) {
                break;
            }
            assert!(
                process.is_running(),
                "serve exited: {}",
                process.stderr_so_far()
            );
            assert!(
                started.elapsed() < STEP,
                "serve never became ready: {}",
                process.stderr_so_far()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        Self {
            process,
            addr,
            data_dir: data_dir.to_path_buf(),
        }
    }

    pub fn start(data_dir: &Path, extra: &[&str]) -> Self {
        Self::start_at(free_addr(), data_dir, extra)
    }

    /// A token signed with this node's key.
    pub fn token(&self, scope: &str, endpoint: Option<&str>) -> String {
        let mut command = fast_relay();
        command
            .args(["token", "issue", "--scope", scope])
            .arg("--data-dir")
            .arg(&self.data_dir);
        if let Some(endpoint) = endpoint {
            command.args(["--endpoint", endpoint]);
        }
        succeed(&mut command)
    }

    /// An operator command against this node.
    pub fn admin(&self) -> Command {
        let mut command = fast_relay();
        command.args([
            "--director-url",
            &self.http_url(),
            "--admin-secret",
            ADMIN_SECRET,
        ]);
        command
    }

    pub fn metric(&self, sample: &str) -> f64 {
        let (_, body) = http_get(self.addr, "/metrics").expect("metrics");
        body.lines()
            .find_map(|line| {
                line.strip_prefix(sample)
                    .and_then(|rest| rest.strip_prefix(' '))
            })
            .map_or(0.0, |value| value.trim().parse().unwrap())
    }
}

/// A TCP service that answers every connection by echoing what it reads.
pub fn echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            std::thread::spawn(move || {
                let mut reader = stream.try_clone().unwrap();
                let mut writer = stream;
                if let Err(error) = std::io::copy(&mut reader, &mut writer) {
                    eprintln!("echo connection ended: {error}");
                }
            });
        }
    });
    addr
}

/// Sends `payload` over a new TCP connection and reads the same number of bytes back.
pub fn echo_through(addr: SocketAddr, payload: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Write as _;
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(payload)?;
    let mut received = vec![0_u8; payload.len()];
    stream.read_exact(&mut received)?;
    Ok(received)
}
