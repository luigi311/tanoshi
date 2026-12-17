#![cfg(unix)]

use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);

struct Server {
    dir: PathBuf,
    process: Child,
}

impl Server {
    fn start() -> Self {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut server = Self::spawn(port);
        let deadline = Instant::now() + TIMEOUT;
        while !is_healthy(port) {
            assert_eq!(server.process.try_wait().unwrap(), None, "server exited");
            assert!(Instant::now() < deadline, "server did not start");
            sleep(Duration::from_millis(20));
        }
        server
    }

    fn spawn(port: u16) -> Self {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-shutdown-{:016x}", rand::random::<u64>()));
        for name in ["plugins", "manga", "downloads", "cache"] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        let root = dir.display();
        fs::write(
            dir.join("config.yml"),
            format!(
                "port: {port}\n\
                 secret: \"shutdown-test-key\"\n\
                 database_path: \"{root}/tanoshi.db\"\n\
                 plugin_path: \"{root}/plugins\"\n\
                 local_path: \"{root}/manga\"\n\
                 download_path: \"{root}/downloads\"\n\
                 cache_path: \"{root}/cache\"\n"
            ),
        )
        .unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_tanoshi"))
            .arg("--config")
            .arg(dir.join("config.yml"))
            .env("TANOSHI_HOME", &dir)
            .env("RUST_LOG", "tanoshi=info")
            .stdin(Stdio::null())
            .stderr(fs::File::create(dir.join("log")).unwrap())
            .spawn()
            .unwrap();
        Self { dir, process }
    }

    fn stop(&mut self, signal: &str) -> ExitStatus {
        let sent = Command::new("kill")
            .args(["-s", signal, &self.process.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        self.wait()
    }

    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "server is still running");
            sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Connecting isn't enough, as the port is open before the server is ready.
fn is_healthy(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    let request = b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    let mut response = String::new();
    stream.write_all(request).is_ok()
        && stream.read_to_string(&mut response).is_ok()
        && response.starts_with("HTTP/1.1 200")
}

#[test]
fn a_port_in_use_is_an_error() {
    let other = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = other.local_addr().unwrap().port();
    let mut server = Server::spawn(port);

    let status = server.wait();

    assert_eq!(status.code(), Some(1));
    let log = fs::read_to_string(server.dir.join("log")).unwrap();
    assert!(
        log.contains(&format!("failed to listen on port {port}")),
        "{log}"
    );
    assert!(!log.contains("server listening"), "{log}");
    // It didn't touch what the other server may be using.
    assert!(!server.dir.join("tanoshi.db").exists());
}

#[test]
fn stop_signals_close_the_database() {
    // Ctrl+C sends INT; Docker and systemd send TERM.
    for signal in ["INT", "TERM"] {
        let mut server = Server::start();

        let status = server.stop(signal);

        assert!(status.success(), "SIG{signal}: {status}");
        assert!(
            !server.dir.join("tanoshi.db-wal").exists(),
            "SIG{signal} left data in the WAL"
        );
    }
}
