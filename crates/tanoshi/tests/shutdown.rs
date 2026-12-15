#![cfg(unix)]

use std::{
    fs,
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
        let dir =
            std::env::temp_dir().join(format!("tanoshi-shutdown-{:016x}", rand::random::<u64>()));
        for name in ["plugins", "manga", "downloads", "cache"] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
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
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Self { dir, process };

        let deadline = Instant::now() + TIMEOUT;
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert_eq!(server.process.try_wait().unwrap(), None, "server exited");
            assert!(Instant::now() < deadline, "server did not start");
            sleep(Duration::from_millis(20));
        }
        server
    }

    fn stop(&mut self, signal: &str) -> ExitStatus {
        let sent = Command::new("kill")
            .args(["-s", signal, &self.process.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "server ignored SIG{signal}");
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
