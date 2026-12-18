use std::{
    env::consts::DLL_PREFIX,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use tanoshi_vm::{PLUGIN_EXTENSION, extension::plugin_file_name};

const SETTINGS: &[u8] = b"TANOSHI-TEST-SOURCE-SETTINGS....................................";

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
// A fork can inherit another test's writable copy handle until exec closes it.
// Keep copying and spawning mutually exclusive to avoid Linux ETXTBSY errors.
static EXECUTABLE_LOCK: Mutex<()> = Mutex::new(());

fn executable_name() -> String {
    format!("tanoshi-cli{}", std::env::consts::EXE_SUFFIX)
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "tanoshi-cli-test-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("plugins")).unwrap();
        // Exercise the shipped, single-binary layout without a sibling worker.
        {
            let _guard = EXECUTABLE_LOCK.lock().unwrap();
            fs::copy(
                env!("CARGO_BIN_EXE_tanoshi-cli"),
                path.join(executable_name()),
            )
            .unwrap();
        }
        Self(path)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(self.0.join(executable_name()));
        command
            .current_dir(&self.0)
            .env_remove("TANOSHI_EXTENSION_WORKER")
            .env("PATH", "")
            .args(["--path", "plugins", "generate-json"]);
        command
    }

    fn index_path(&self) -> PathBuf {
        self.0
            .join("output")
            .join(env!("TARGET"))
            .join("index.json")
    }

    /// The test plugin of the server's tests, as a source with this ID and name.
    fn plugin(&self, file: &str, id: i64, name: &str) {
        let path = Path::new(env!("CARGO_BIN_EXE_tanoshi-cli"))
            .with_file_name("examples")
            .join(format!("{DLL_PREFIX}test_source.{PLUGIN_EXTENSION}"));
        let mut plugin = fs::read(&path).unwrap_or_else(|error| {
            panic!(
                "{}: {error}; build it with `cargo build -p tanoshi --example test_source`",
                path.display()
            )
        });
        let start = plugin
            .windows(SETTINGS.len())
            .position(|bytes| bytes == SETTINGS)
            .unwrap();
        let settings = format!("{:64}", format!("{id} 1.0.0 accept {name}"));
        plugin[start..start + SETTINGS.len()].copy_from_slice(settings.as_bytes());
        let file = format!("{file}.{PLUGIN_EXTENSION}");
        fs::write(self.0.join("plugins").join(file), plugin).unwrap();
    }

    /// Generates a repository, which must fail without replacing the last one.
    fn refused(&self) -> String {
        let index = self.index_path();
        fs::create_dir_all(index.parent().unwrap()).unwrap();
        fs::write(&index, "previous").unwrap();
        let stderr = failure_stderr(command_output(&mut self.command()));
        assert_eq!(fs::read_to_string(&index).unwrap(), "previous");
        assert_eq!(fs::read_dir(index.parent().unwrap()).unwrap().count(), 1);
        stderr
    }

    fn broken_plugin(&self) {
        fs::write(
            self.0
                .join("plugins")
                .join(format!("broken.{PLUGIN_EXTENSION}")),
            b"invalid dynamic library",
        )
        .unwrap();
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn command_output(command: &mut Command) -> Output {
    let child = {
        let _guard = EXECUTABLE_LOCK.lock().unwrap();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    // Once spawn completes, inherited copy handles are closed. Waiting for
    // children and checking their output can still happen concurrently.
    child.wait_with_output().unwrap()
}

fn failure_stderr(output: Output) -> String {
    assert!(
        !output.status.success(),
        "generation unexpectedly succeeded"
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn empty_input_does_not_publish_an_empty_index() {
    let workspace = Workspace::new();
    let stderr = failure_stderr(command_output(&mut workspace.command()));
    assert!(stderr.contains("no extensions found"), "{stderr}");
    assert!(!workspace.index_path().exists());
}

#[test]
fn bundled_worker_load_failure_preserves_previous_repository() {
    let workspace = Workspace::new();
    workspace.broken_plugin();
    let index = workspace.index_path();
    fs::create_dir_all(index.parent().unwrap()).unwrap();
    let previous_index = r#"[{"id":123,"name":"Previous source"}]"#;
    fs::write(&index, previous_index).unwrap();
    let binary = index
        .parent()
        .unwrap()
        .join(format!("broken.{PLUGIN_EXTENSION}"));
    fs::write(&binary, b"previous plugin binary").unwrap();
    let unrelated = workspace.0.join("output").join("another-target");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("plugin"), b"another platform").unwrap();

    let stderr = failure_stderr(command_output(&mut workspace.command()));
    assert!(stderr.contains("failed to load broken"), "{stderr}");
    // The child started and attempted loading the library, then closed its pipe.
    // A missing standalone worker would instead fail at process creation.
    assert!(
        stderr.contains("failed to read extension worker readiness"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(&index).unwrap(), previous_index);
    assert_eq!(fs::read(binary).unwrap(), b"previous plugin binary");
    assert_eq!(
        fs::read(unrelated.join("plugin")).unwrap(),
        b"another platform"
    );
    assert_eq!(fs::read_dir(index.parent().unwrap()).unwrap().count(), 2);
    assert_eq!(fs::read_dir(workspace.0.join("output")).unwrap().count(), 2);
}

#[test]
fn explicit_worker_override_is_respected_and_failure_is_fatal() {
    let workspace = Workspace::new();
    workspace.broken_plugin();
    let stderr = failure_stderr(command_output(workspace.command().env(
        "TANOSHI_EXTENSION_WORKER",
        workspace.0.join("missing-worker"),
    )));
    assert!(stderr.contains("missing-worker"), "{stderr}");
    assert!(stderr.contains("source index was not written"), "{stderr}");
    assert!(!workspace.index_path().exists());
    assert_eq!(fs::read_dir(workspace.0.join("output")).unwrap().count(), 0);
}

#[test]
fn every_source_is_published_under_the_name_servers_download() {
    let workspace = Workspace::new();
    workspace.plugin(&format!("{DLL_PREFIX}nhentai"), 6, "nhentai");
    workspace.plugin(&format!("{DLL_PREFIX}guya"), 7, "Guya");
    workspace.plugin(&format!("{DLL_PREFIX}mangadex"), 2, "Mangadex");

    let output = command_output(&mut workspace.command());
    assert!(output.status.success(), "{output:?}");
    let index: Vec<serde_json::Value> =
        serde_json::from_str(&fs::read_to_string(workspace.index_path()).unwrap()).unwrap();
    let sources: Vec<_> = index
        .iter()
        .map(|source| {
            (
                source["id"].as_i64().unwrap(),
                source["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(sources, [(2, "Mangadex"), (6, "nhentai"), (7, "Guya")]);
    let repository = workspace.index_path().with_file_name("");
    for (_, name) in sources {
        assert!(repository.join(plugin_file_name(name)).is_file(), "{name}");
    }
    assert_eq!(fs::read_dir(repository).unwrap().count(), 4);
}

#[test]
fn two_sources_with_one_id_are_refused() {
    let workspace = Workspace::new();
    workspace.plugin("guya", 7, "Guya");
    workspace.plugin("nhentai", 7, "nhentai");
    let stderr = workspace.refused();
    assert!(
        stderr.contains("has the source ID of another extension"),
        "{stderr}"
    );
}

#[test]
fn a_source_whose_name_isnt_its_file_name_is_refused() {
    let workspace = Workspace::new();
    workspace.plugin("guya", 7, "Guya Scans");
    let stderr = workspace.refused();
    let expected = plugin_file_name("Guya Scans");
    assert!(
        stderr.contains(&format!("servers download it as {expected}")),
        "{stderr}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn two_files_published_under_one_name_are_refused() {
    let workspace = Workspace::new();
    workspace.plugin("libguya", 7, "Guya");
    workspace.plugin("guya", 8, "Guya");
    let stderr = workspace.refused();
    assert!(
        stderr.contains("two extensions would be published as guya.so"),
        "{stderr}"
    );
}
