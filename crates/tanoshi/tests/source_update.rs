//! Installs and updates real plugins from a local repository.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::Once,
};

use serde_json::json;
use tanoshi::{
    domain::services::source::SourceService,
    infrastructure::domain::repositories::source::SourceRepositoryImpl,
};
use tanoshi_lib::prelude::{Input, LIB_VERSION, RUSTC_VERSION};
use tanoshi_vm::{PLUGIN_EXTENSION, prelude::ExtensionManager};

const ID: i64 = 7;
const NAME: &str = "Test Source";
const SETTINGS: &[u8] = b"TANOSHI-TEST-SOURCE-SETTINGS....................................";

/// The test plugin with its settings filled in.
fn plugin(id: i64, version: &str, preferences: &str, name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_BIN_EXE_tanoshi"))
        .with_file_name("examples")
        .join(format!(
            "{}test_source.{PLUGIN_EXTENSION}",
            std::env::consts::DLL_PREFIX
        ));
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
    let settings = format!("{:64}", format!("{id} {version} {preferences} {name}"));
    plugin[start..start + SETTINGS.len()].copy_from_slice(settings.as_bytes());
    plugin
}

struct Fixture {
    dir: PathBuf,
    repo_url: String,
    manager: ExtensionManager,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    /// Installs version 1.10.0 and saves a preference for it.
    async fn new() -> Self {
        static WORKER: Once = Once::new();
        // SAFETY: every test waits here before it reads the environment.
        WORKER.call_once(|| unsafe {
            std::env::set_var("TANOSHI_EXTENSION_WORKER", env!("CARGO_BIN_EXE_tanoshi"));
        });

        let dir =
            std::env::temp_dir().join(format!("tanoshi-source-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(dir.join("plugins")).unwrap();
        fs::create_dir_all(dir.join("repo")).unwrap();
        let fixture = Self {
            repo_url: serve(dir.join("repo")),
            manager: ExtensionManager::new(dir.join("plugins")),
            dir,
        };
        fixture.publish("1.10.0", Some(plugin(ID, "1.10.0", "accept", NAME)));
        fixture
            .service()
            .install_source(&fixture.repo_url, ID)
            .await
            .unwrap();
        let preference = Input::Text {
            name: "token".to_string(),
            state: Some("saved".to_string()),
        };
        fixture
            .manager
            .set_preferences(ID, vec![preference])
            .await
            .unwrap();
        fixture
    }

    fn preferences(&self) -> PathBuf {
        self.dir
            .join("plugins/preferences")
            .join(format!("{ID}.json"))
    }

    fn service(&self) -> SourceService<SourceRepositoryImpl> {
        SourceService::new(SourceRepositoryImpl::new(self.manager.clone()))
    }

    /// Lists a version in the repository, with a file unless it's missing.
    fn publish(&self, version: &str, plugin: Option<Vec<u8>>) {
        self.publish_as(NAME, version, plugin);
    }

    fn publish_as(&self, name: &str, version: &str, plugin: Option<Vec<u8>>) {
        let repo = self.dir.join("repo");
        let index = json!([{
            "id": ID,
            "name": name,
            "url": "",
            "version": version,
            "rustc_version": RUSTC_VERSION,
            "lib_version": LIB_VERSION,
            "icon": "",
        }]);
        fs::write(repo.join("index.json"), index.to_string()).unwrap();
        let file = repo.join(format!("{}.{PLUGIN_EXTENSION}", name.to_lowercase()));
        match plugin {
            Some(plugin) => fs::write(file, plugin).unwrap(),
            None => fs::remove_file(file).unwrap(),
        }
    }

    async fn update(&self) -> Result<(), String> {
        self.service()
            .update_source(&self.repo_url, ID)
            .await
            .map_err(|error| error.to_string())
    }

    /// Checks the version that answers, now and after a restart.
    async fn assert_running(&self, version: &str) {
        assert_eq!(pages(&self.manager).await, [version, "saved"]);

        let plugins = self.dir.join("plugins");
        let mut files = fs::read_dir(&plugins)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            // The running worker's private copy.
            .filter(|name| !name.starts_with(".tanoshi-staged-"))
            .collect::<Vec<_>>();
        files.sort();
        assert_eq!(
            files,
            [
                "preferences".to_string(),
                format!("test source.{PLUGIN_EXTENSION}")
            ]
        );
        assert!(self.preferences().is_file());

        let restarted = ExtensionManager::new(&plugins);
        restarted.load_all().await.unwrap();
        assert_eq!(restarted.list().await.unwrap().len(), 1);
        assert_eq!(pages(&restarted).await, [version, "saved"]);
    }
}

async fn pages(manager: &ExtensionManager) -> Vec<String> {
    manager.get_pages(ID, String::new()).await.unwrap()
}

/// Serves `/<name>` and `/<target>/<name>` from a directory. A missing file is
/// answered with an error page, like on a real host.
fn serve(dir: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
            let request = lines.next().unwrap();
            lines.find(String::is_empty);
            let path = request.split(' ').nth(1).unwrap().replace("%20", " ");
            let (status, body) = match fs::read(dir.join(path.rsplit('/').next().unwrap())) {
                Ok(body) => ("200 OK", body),
                Err(_) => ("404 Not Found", b"not found".to_vec()),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_replaces_the_source_and_keeps_its_preferences() {
    let fixture = Fixture::new().await;
    fixture.assert_running("1.10.0").await;
    fixture.publish("1.11.0", Some(plugin(ID, "1.11.0", "accept", NAME)));
    fixture.update().await.unwrap();
    fixture.assert_running("1.11.0").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_update_keeps_the_installed_source() {
    let fixture = Fixture::new().await;
    for (file, expected) in [
        (None, "404"),
        (Some(b"not a plugin".to_vec()), "failed to start"),
        (
            Some(plugin(ID, "2.0.0", "reject", NAME)),
            "unknown preference",
        ),
        (
            Some(plugin(8, "2.0.0", "accept", NAME)),
            "expected source 7",
        ),
        // The file is older than the index says.
        (Some(plugin(ID, "1.9.0", "accept", NAME)), "not newer"),
    ] {
        fixture.publish("2.0.0", file);
        let error = fixture.update().await.unwrap_err();
        assert!(error.contains(expected), "{expected}: {error}");
        fixture.assert_running("1.10.0").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_cannot_silently_discard_unreadable_preferences() {
    let fixture = Fixture::new().await;
    let path = fixture.preferences();
    fs::write(&path, "{").unwrap();
    fixture.publish("2.0.0", Some(plugin(ID, "2.0.0", "accept", NAME)));
    assert!(
        fixture
            .update()
            .await
            .unwrap_err()
            .contains("invalid preferences")
    );
    assert_eq!(pages(&fixture.manager).await, ["1.10.0", "saved"]);
    let restarted = ExtensionManager::new(fixture.dir.join("plugins"));
    restarted.load_all().await.unwrap();
    assert_eq!(pages(&restarted).await, ["1.10.0", ""]);
    assert_eq!(fs::read_to_string(&path).unwrap(), "{");

    restarted
        .set_preferences(
            ID,
            vec![Input::Text {
                name: "token".into(),
                state: Some("repaired".into()),
            }],
        )
        .await
        .unwrap();
    let repaired = ExtensionManager::new(fixture.dir.join("plugins"));
    repaired.load_all().await.unwrap();
    assert_eq!(pages(&repaired).await, ["1.10.0", "repaired"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_must_be_a_newer_version() {
    let fixture = Fixture::new().await;
    for version in ["1.9.0", "1.10.0"] {
        fixture.publish(version, Some(plugin(ID, version, "accept", NAME)));
        let error = fixture.update().await.unwrap_err();
        assert!(error.contains("No new version"), "{error}");
        fixture.assert_running("1.10.0").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_source_replaces_the_old_file() {
    let fixture = Fixture::new().await;
    let renamed = plugin(ID, "2.0.0", "accept", "Renamed");
    fixture.publish_as("Renamed", "2.0.0", Some(renamed));
    fixture.update().await.unwrap();

    let plugins = fixture.dir.join("plugins");
    let restarted = ExtensionManager::new(&plugins);
    restarted.load_all().await.unwrap();
    for manager in [&fixture.manager, &restarted] {
        let sources = manager.list().await.unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "Renamed");
        assert_eq!(pages(manager).await, ["2.0.0", "saved"]);
    }

    // A version that already renamed the source used its new display name.
    let stable = fixture.preferences();
    let stale = plugins.join("test source.json");
    fs::rename(&stable, &stale).unwrap();
    let latest = fs::read_to_string(&stale)
        .unwrap()
        .replace("saved", "latest");
    fs::write(plugins.join("renamed.json"), latest).unwrap();
    let legacy = ExtensionManager::new(&plugins);
    legacy.load_all().await.unwrap();
    assert_eq!(pages(&legacy).await, ["2.0.0", "latest"]);
    assert!(stable.is_file());

    let restarted = ExtensionManager::new(&plugins);
    restarted.load_all().await.unwrap();
    assert_eq!(pages(&restarted).await, ["2.0.0", "latest"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_installed_source_migrates_its_legacy_preferences_on_startup() {
    let fixture = Fixture::new().await;
    let plugins = fixture.dir.join("plugins");
    let legacy = plugins.join("test source.json");
    fs::rename(fixture.preferences(), &legacy).unwrap();
    fs::remove_dir(plugins.join("preferences")).unwrap();

    let restarted = ExtensionManager::new(&plugins);
    restarted.load_all().await.unwrap();
    assert_eq!(pages(&restarted).await, ["1.10.0", "saved"]);
    assert!(fixture.preferences().is_file());
    assert!(!legacy.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn reinstalling_a_renamed_source_keeps_its_settings() {
    let fixture = Fixture::new().await;
    fixture.publish_as(
        "Renamed",
        "2.0.0",
        Some(plugin(ID, "2.0.0", "accept", "Renamed")),
    );
    fixture.update().await.unwrap();
    fixture
        .manager
        .set_preferences(
            ID,
            vec![Input::Text {
                name: "token".into(),
                state: Some("latest".into()),
            }],
        )
        .await
        .unwrap();
    fixture.service().uninstall_source(ID).await.unwrap();
    fixture
        .service()
        .install_source(&fixture.repo_url, ID)
        .await
        .unwrap();
    assert_eq!(pages(&fixture.manager).await, ["2.0.0", "latest"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_installed_source_can_be_updated() {
    let fixture = Fixture::new().await;
    fixture.service().uninstall_source(ID).await.unwrap();
    fixture.publish("2.0.0", Some(plugin(ID, "2.0.0", "accept", NAME)));
    let error = fixture.update().await.unwrap_err();
    assert!(error.contains("source not found"), "{error}");
    assert!(fixture.manager.list().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn installing_a_source_does_not_replace_another_with_the_same_name() {
    let fixture = Fixture::new().await;
    fixture.publish("2.0.0", Some(plugin(8, "2.0.0", "accept", NAME)));
    let install = fixture.manager.install(&fixture.repo_url, NAME, 8).await;
    let error = install.unwrap_err().to_string();
    assert!(error.contains("already used by Test Source (7)"), "{error}");
    fixture.assert_running("1.10.0").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reused_filename_does_not_shadow_another_sources_display_settings() {
    for (startup, other_has_settings) in [(true, true), (true, false), (false, true)] {
        let fixture = Fixture::new().await;
        let plugins = fixture.dir.join("plugins");
        fixture.publish_as(
            "Renamed",
            "2.0.0",
            Some(plugin(ID, "2.0.0", "accept", "Renamed")),
        );
        fixture.update().await.unwrap();
        fs::rename(fixture.preferences(), plugins.join("renamed.json")).unwrap();
        // The file named "renamed" now identifies itself as "Other".
        fs::write(
            plugins.join(format!("renamed.{PLUGIN_EXTENSION}")),
            plugin(8, "1.0.0", "accept", "Other"),
        )
        .unwrap();
        let other = fs::read_to_string(plugins.join("renamed.json"))
            .unwrap()
            .replace("saved", "other");
        if other_has_settings {
            fs::write(plugins.join("other.json"), other).unwrap();
        }

        if startup {
            let restarted = ExtensionManager::new(&plugins);
            if !other_has_settings {
                restarted.load("renamed").await.unwrap();
            }
            restarted.load_all().await.unwrap();
            assert_eq!(pages(&restarted).await, ["2.0.0", "saved"]);
            let expected = if other_has_settings { "other" } else { "" };
            assert_eq!(
                restarted.get_pages(8, String::new()).await.unwrap(),
                ["1.0.0", expected]
            );
        } else {
            fixture.publish_as(
                "Renamed",
                "3.0.0",
                Some(plugin(ID, "3.0.0", "accept", "Renamed")),
            );
            fixture.update().await.unwrap();
            assert_eq!(pages(&fixture.manager).await, ["3.0.0", "saved"]);
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn saving_preferences_preserves_private_file_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    fs::set_permissions(fixture.preferences(), fs::Permissions::from_mode(0o600)).unwrap();
    fixture
        .manager
        .set_preferences(
            ID,
            vec![Input::Text {
                name: "token".into(),
                state: Some("updated".into()),
            }],
        )
        .await
        .unwrap();
    assert_eq!(
        fs::metadata(fixture.preferences())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_identity_probe_keeps_legacy_preferences_in_place() {
    for (name, has_display) in [("unrelated", false), ("renamed", true), ("unrelated", true)] {
        let fixture = Fixture::new().await;
        fixture.publish_as(
            "Renamed",
            "2.0.0",
            Some(plugin(ID, "2.0.0", "accept", "Renamed")),
        );
        fixture.update().await.unwrap();
        let plugins = fixture.dir.join("plugins");
        let original = plugins.join("test source.json");
        fs::rename(fixture.preferences(), &original).unwrap();
        fs::write(plugins.join(format!("{name}.{PLUGIN_EXTENSION}")), "broken").unwrap();
        let display = plugins.join("renamed.json");
        if has_display {
            fs::write(
                &display,
                fs::read_to_string(&original)
                    .unwrap()
                    .replace("saved", "ambiguous"),
            )
            .unwrap();
        }

        let restarted = ExtensionManager::new(&plugins);
        restarted.load("test source").await.unwrap();
        assert_eq!(pages(&restarted).await, ["2.0.0", "saved"]);
        fixture.publish_as(
            "Renamed",
            "3.0.0",
            Some(plugin(ID, "3.0.0", "accept", "Renamed")),
        );
        fixture.update().await.unwrap();
        assert_eq!(pages(&fixture.manager).await, ["3.0.0", "saved"]);
        assert!(original.is_file());
        assert!(!fixture.preferences().exists());
        if has_display {
            assert!(fs::read_to_string(display).unwrap().contains("ambiguous"));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn another_filename_can_claim_the_same_display_preferences() {
    let fixture = Fixture::new().await;
    fixture.publish_as(
        "Renamed",
        "2.0.0",
        Some(plugin(ID, "2.0.0", "accept", "Renamed")),
    );
    fixture.update().await.unwrap();
    let plugins = fixture.dir.join("plugins");
    let display = plugins.join("renamed.json");
    fs::rename(fixture.preferences(), &display).unwrap();
    fs::write(
        plugins.join(format!("other.{PLUGIN_EXTENSION}")),
        plugin(8, "1.0.0", "accept", "Renamed"),
    )
    .unwrap();

    let restarted = ExtensionManager::new(&plugins);
    restarted.load("test source").await.unwrap();
    assert_eq!(pages(&restarted).await, ["2.0.0", ""]);
    assert!(display.is_file());

    fixture.publish_as(
        "Renamed",
        "3.0.0",
        Some(plugin(ID, "3.0.0", "accept", "Renamed")),
    );
    fixture.update().await.unwrap();
    assert_eq!(pages(&fixture.manager).await, ["3.0.0", ""]);
    assert!(display.is_file());
    assert!(!fixture.preferences().exists());

    // The other source cannot take the file even if its filename matches.
    fs::rename(
        plugins.join(format!("other.{PLUGIN_EXTENSION}")),
        plugins.join(format!("renamed.{PLUGIN_EXTENSION}")),
    )
    .unwrap();
    restarted.load("renamed").await.unwrap();
    assert!(display.is_file());
}

fn token(value: &str) -> Vec<Input> {
    vec![Input::Text {
        name: "token".into(),
        state: Some(value.into()),
    }]
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_save_that_cant_be_written_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    let folder = fixture.dir.join("plugins/preferences");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    if fs::write(folder.join("probe"), "").is_ok() {
        eprintln!("skipped: the folder can be written anyway, as root");
        return;
    }
    let saved = fixture.manager.set_preferences(ID, token("unsaved")).await;
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(saved.is_err());
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    fixture.assert_running("1.10.0").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_that_cant_replace_the_saved_file_changes_nothing() {
    let fixture = Fixture::new().await;
    // Nothing can be renamed over a folder that has files.
    fs::remove_file(fixture.preferences()).unwrap();
    fs::create_dir(fixture.preferences()).unwrap();
    fs::write(fixture.preferences().join("file"), "").unwrap();

    let saved = fixture.manager.set_preferences(ID, token("unsaved")).await;

    assert!(saved.is_err());
    assert_eq!(pages(&fixture.manager).await, ["1.10.0", "saved"]);
    let folder = fixture.dir.join("plugins/preferences");
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_that_the_source_refuses_changes_nothing() {
    let fixture = Fixture::new().await;
    let plugins = fixture.dir.join("plugins");
    let file = plugins.join(format!("refusing.{PLUGIN_EXTENSION}"));
    fs::write(file, plugin(8, "1.0.0", "reject", "Refusing")).unwrap();
    fixture.manager.load("refusing").await.unwrap();

    let error = fixture
        .manager
        .set_preferences(8, token("refused"))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("unknown preference"),
        "{error:#}"
    );
    assert!(!plugins.join("preferences/8.json").exists());
    let restarted = ExtensionManager::new(&plugins);
    restarted.load_all().await.unwrap();
    for manager in [&fixture.manager, &restarted] {
        let pages = manager.get_pages(8, String::new()).await.unwrap();
        assert_eq!(pages, ["1.0.0", ""]);
    }
}
