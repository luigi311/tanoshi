use anyhow::{Context, Result, anyhow, ensure};
use directories::ProjectDirs;
use rand::distr::Alphanumeric;
use rand::{RngExt, rng};
use serde::{Deserialize, Serialize};
use std::{
    io::{ErrorKind, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tanoshi_vm::extension::manager::{
    DEFAULT_IMAGE_TIMEOUT, DEFAULT_MAX_CONCURRENT_CALLS, DEFAULT_METADATA_TIMEOUT,
};

/// Whoever knows the secret can sign in as anyone, so it must be hard to guess.
const MIN_SECRET_LEN: usize = 16;
/// Was in the example in `CONFIGURATION.md`.
const EXAMPLE_SECRET: &str = "replace-with-your-own-random-secret";

#[derive(Deserialize, Serialize, Clone)]
pub struct TelegramConfig {
    pub name: String,
    pub token: String,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct PushoverConfig {
    pub application_key: String,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct GotifyConfig {
    pub base_url: String,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct MyAnimeListConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct AniListConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LocalFolder {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum LocalFolders {
    Single(String),
    Multiple(Vec<LocalFolder>),
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct ExtensionConfig {
    #[serde(default = "default_extension_max_concurrent_calls")]
    pub max_concurrent_calls_per_source: usize,
    #[serde(default = "default_extension_metadata_timeout_secs")]
    pub metadata_timeout_secs: u64,
    #[serde(default = "default_extension_image_timeout_secs")]
    pub image_timeout_secs: u64,
}

impl Default for ExtensionConfig {
    fn default() -> Self {
        Self {
            max_concurrent_calls_per_source: default_extension_max_concurrent_calls(),
            metadata_timeout_secs: default_extension_metadata_timeout_secs(),
            image_timeout_secs: default_extension_image_timeout_secs(),
        }
    }
}

/// Has no `Debug`, like every type with a secret, so that it can't end up in a
/// log. [`Config::summary`] is for that.
#[derive(Deserialize, Serialize, Clone)]
pub struct Config {
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip, default = "default_extension_repository")]
    pub extension_repository: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_database_path")]
    pub database_path: String,
    #[serde(default = "default_create_database")]
    pub create_database: bool,
    /// [`Config::open`] generates one if it is missing.
    #[serde(default)]
    pub secret: String,
    #[serde(default = "default_update_interval")]
    pub update_interval: u64,
    #[serde(default = "default_max_concurrent_update_sources")]
    pub max_concurrent_update_sources: usize,
    #[serde(default)]
    pub auto_download_chapters: bool,
    #[serde(default = "default_plugin_path")]
    pub plugin_path: String,
    #[serde(default)]
    pub extension: ExtensionConfig,
    #[serde(default = "default_local_folders")]
    pub local_path: LocalFolders,
    #[serde(default = "default_download_path")]
    pub download_path: String,
    #[serde(default = "default_cache_path")]
    pub cache_path: String,
    #[serde(default)]
    pub enable_playground: bool,
    pub telegram: Option<TelegramConfig>,
    pub pushover: Option<PushoverConfig>,
    pub gotify: Option<GotifyConfig>,
    pub myanimelist: Option<MyAnimeListConfig>,
    pub anilist: Option<AniListConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            path: tanoshi_home().join("config.yml"),
            extension_repository: default_extension_repository(),
            base_url: None,
            port: default_port(),
            database_path: default_database_path(),
            create_database: default_create_database(),
            secret: default_secret(),
            update_interval: default_update_interval(),
            max_concurrent_update_sources: default_max_concurrent_update_sources(),
            auto_download_chapters: false,
            plugin_path: default_plugin_path(),
            extension: ExtensionConfig::default(),
            local_path: default_local_folders(),
            download_path: default_download_path(),
            cache_path: default_cache_path(),
            enable_playground: false,
            telegram: None,
            pushover: None,
            gotify: None,
            myanimelist: None,
            anilist: None,
        }
    }
}

fn tanoshi_home() -> PathBuf {
    // If TANOSHI_HOME is explicitly set, prefer that
    if let Ok(path) = std::env::var("TANOSHI_HOME") {
        return PathBuf::from(path);
    }

    // Check for legacy directory ~/.tanoshi
    let legacy_dir = dirs::home_dir()
        .expect("Home directory should exist")
        .join(".tanoshi");
    if legacy_dir.exists() {
        return legacy_dir;
    }

    // Use XDG directories
    let proj_dirs = ProjectDirs::from("com", "luigi311", "tanoshi")
        .expect("Could not determine project directory");
    proj_dirs.data_dir().to_path_buf()
}

fn default_port() -> u16 {
    80
}

fn default_extension_repository() -> String {
    format!(
        "https://raw.githubusercontent.com/luigi311/tanoshi-extensions/{}",
        tanoshi_lib::RUSTC_VERSION
    )
}

fn default_update_interval() -> u64 {
    3600
}

fn default_max_concurrent_update_sources() -> usize {
    2
}

fn default_extension_max_concurrent_calls() -> usize {
    DEFAULT_MAX_CONCURRENT_CALLS
}

fn default_extension_metadata_timeout_secs() -> u64 {
    DEFAULT_METADATA_TIMEOUT.as_secs()
}

fn default_extension_image_timeout_secs() -> u64 {
    DEFAULT_IMAGE_TIMEOUT.as_secs()
}

fn default_secret() -> String {
    let mut rng = rng();
    (0..MIN_SECRET_LEN)
        .map(|_| char::from(rng.sample(Alphanumeric)))
        .collect()
}

fn default_database_path() -> String {
    let path = tanoshi_home();
    if !path.exists() {
        let _ = std::fs::create_dir_all(&path);
    }
    path.join("tanoshi.db").display().to_string()
}

fn default_create_database() -> bool {
    true
}

fn default_plugin_path() -> String {
    let path = tanoshi_home().join("plugins");
    if !path.exists() {
        let _ = std::fs::create_dir_all(&path);
    }
    path.display().to_string()
}

fn default_local_folders() -> LocalFolders {
    LocalFolders::Single(default_local_path())
}

fn default_local_path() -> String {
    let path = tanoshi_home().join("manga");
    if !path.exists() {
        let _ = std::fs::create_dir_all(&path);
    }
    path.display().to_string()
}

fn default_download_path() -> String {
    let path = tanoshi_home().join("downloads");
    if !path.exists() {
        let _ = std::fs::create_dir_all(&path);
    }
    path.display().to_string()
}

fn default_cache_path() -> String {
    let path = tanoshi_home().join("cache");
    if !path.exists() {
        let _ = std::fs::create_dir_all(&path);
    }
    path.display().to_string()
}

impl Config {
    /// Reads the settings, or writes the defaults if there is no file yet.
    pub fn open<P: AsRef<Path>>(path: Option<P>) -> Result<Config> {
        let path = match path {
            Some(path) => path.as_ref().to_path_buf(),
            None => tanoshi_home().join("config.yml"),
        };
        let contents = match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let config = Config {
                    path,
                    ..Default::default()
                };
                config.create()?;
                info!("Write default config at {:?}", config.path);
                return Ok(config);
            }
            // The file has settings that must not be replaced with defaults.
            Err(error) => {
                return Err(error).with_context(|| format!("can't read {}", path.display()));
            }
        };

        info!("Open config from {path:?}");
        let mut config =
            Self::parse(&contents).with_context(|| format!("can't use {}", path.display()))?;
        config.path = path;
        if config.secret.is_empty() {
            config.secret = default_secret();
            match config.add_secret(&contents) {
                Ok(()) => info!("Add a secret to {:?}", config.path),
                Err(error) => warn!(
                    "can't add a secret to {}, so everyone has to sign in again after each \
                     restart until you set one: {error:#}",
                    config.path.display()
                ),
            }
        }

        Ok(config)
    }

    /// The settings that help to find a problem, without any secret.
    pub fn summary(&self) -> String {
        let integrations = [
            ("telegram", self.telegram.is_some()),
            ("pushover", self.pushover.is_some()),
            ("gotify", self.gotify.is_some()),
            ("myanimelist", self.myanimelist.is_some()),
            ("anilist", self.anilist.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, is_set)| is_set.then_some(name))
        .collect::<Vec<_>>();

        format!(
            "port={} database_path={:?} plugin_path={:?} local_path={:?} download_path={:?} \
             cache_path={:?} update_interval={} max_concurrent_update_sources={} \
             auto_download_chapters={} enable_playground={} extension={:?} integrations={:?}",
            self.port,
            self.database_path,
            self.plugin_path,
            self.local_path,
            self.download_path,
            self.cache_path,
            self.update_interval,
            self.max_concurrent_update_sources,
            self.auto_download_chapters,
            self.enable_playground,
            self.extension,
            integrations,
        )
    }

    /// The secret is empty if there is none.
    fn parse(contents: &str) -> Result<Self> {
        // Windows editors may add a mark that would become part of the first key.
        let contents = contents.trim_start_matches('\u{feff}');
        let config: Self = serde_yaml2::from_str(contents)
            .map_err(|error| anyhow!(without_value(&error.to_string(), contents)))?;
        if !config.secret.is_empty() {
            ensure!(
                config.secret.chars().count() >= MIN_SECRET_LEN,
                "secret must have at least {MIN_SECRET_LEN} characters; remove it to have one \
                 generated"
            );
            ensure!(
                config.secret != EXAMPLE_SECRET,
                "secret is the public one from the documentation; remove it to have one generated"
            );
        }

        Ok(config)
    }

    /// Writes a new file. It only gets its name once it is complete, as part of
    /// a file could pass for a complete one.
    fn create(&self) -> Result<()> {
        let mut temp = self.path.clone().into_os_string();
        temp.push(format!(".{:016x}.tmp", rand::random::<u64>()));
        let contents = serde_yaml2::to_string(self)?;
        let result = std::fs::write(&temp, contents)
            .and_then(|()| std::fs::rename(&temp, &self.path))
            .with_context(|| format!("can't write {}", self.path.display()));
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }

    /// Adds the generated secret at the end of the file, which keeps its
    /// comments and layout.
    fn add_secret(&self, contents: &str) -> Result<()> {
        let newline = if contents.ends_with('\n') { "" } else { "\n" };
        let line = format!("{newline}secret: \"{}\"\n", self.secret);
        // Not every layout can be extended like this.
        let changed = Self::parse(&format!("{contents}{line}"))?;
        ensure!(
            serde_yaml2::to_string(&changed)? == serde_yaml2::to_string(self)?,
            "the layout of the file is not supported"
        );
        // Not replaced by a new file, as it can be a link or mounted on its own.
        let mut file = std::fs::OpenOptions::new().write(true).open(&self.path)?;
        file.seek(SeekFrom::End(0))?;
        let result = file.write_all(line.as_bytes());
        if result.is_err() {
            // Part of the line would make the file unusable.
            file.set_len(contents.len() as u64)?;
        }

        Ok(result?)
    }
}

/// A parser error without the misplaced value, which can be a token.
fn without_value(error: &str, contents: &str) -> String {
    let Some(value) = error
        .strip_prefix("Error while parsing scalar ")
        .and_then(|error| error.strip_suffix(" into number"))
    else {
        return error
            .split(", got: ")
            .next()
            .unwrap_or_default()
            .to_string();
    };
    // This error has no position, so look for the value.
    let line = contents.lines().position(|line| {
        let found = line.split_once(": ").map(|(_, value)| value);
        let found = found.and_then(|value| value.split(" #").next());
        found.is_some_and(|found| found.trim().trim_matches(['"', '\'']) == value)
    });
    match line {
        Some(line) => format!("Expected a number at Line: {}", line + 1),
        None => "Expected a number".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("tanoshi-config-{:016x}", rand::random::<u64>()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> PathBuf {
            self.0.join("config.yml")
        }

        fn files(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Every path is set, so that no default folders are created.
    const SETTINGS: &str = "# My server
port: 8080 # behind a proxy
database_path: /data/t.db
plugin_path: /data/plugins
local_path: /data/manga
download_path: /data/downloads
cache_path: /data/cache";

    fn open(dir: &Dir) -> Result<Config> {
        Config::open(Some(dir.path()))
    }

    fn open_error(dir: &Dir) -> String {
        format!("{:#}", open(dir).err().unwrap())
    }

    #[test]
    fn a_new_file_keeps_its_settings() {
        let dir = Dir::new();
        let created = open(&dir).unwrap();
        assert_eq!(created.secret.len(), MIN_SECRET_LEN);
        let contents = fs::read_to_string(dir.path()).unwrap();
        for _ in 0..2 {
            let opened = open(&dir).unwrap();
            assert_eq!(opened.secret, created.secret);
            assert_eq!(opened.database_path, created.database_path);
        }
        assert_eq!(fs::read_to_string(dir.path()).unwrap(), contents);
        assert_eq!(dir.files(), 1);
    }

    #[test]
    fn a_missing_secret_is_added_once() {
        for settings in [
            SETTINGS.to_string(),
            format!("{SETTINGS}\n"),
            format!("\u{feff}{}\r\n", SETTINGS.replace('\n', "\r\n")),
        ] {
            let dir = Dir::new();
            fs::write(dir.path(), &settings).unwrap();
            let first = open(&dir).unwrap();
            assert_eq!(first.port, 8080);
            assert_eq!(first.secret.len(), MIN_SECRET_LEN);

            let contents = fs::read_to_string(dir.path()).unwrap();
            assert!(contents.starts_with(&settings));
            assert_eq!(open(&dir).unwrap().secret, first.secret);
            assert_eq!(fs::read_to_string(dir.path()).unwrap(), contents);
        }
    }

    #[test]
    fn a_secret_that_cannot_be_added_leaves_the_file_alone() {
        let entries = SETTINGS.lines().skip(2).collect::<Vec<_>>().join(", ");
        for settings in [
            format!("{{ {entries} }}"),
            format!("{SETTINGS}\n..."),
            format!("{SETTINGS}\nsecret: \"\""),
        ] {
            let dir = Dir::new();
            fs::write(dir.path(), &settings).unwrap();
            let config = open(&dir).unwrap();
            assert_eq!(config.secret.len(), MIN_SECRET_LEN);
            assert_eq!(config.database_path, "/data/t.db");
            assert_eq!(fs::read_to_string(dir.path()).unwrap(), settings);
        }
    }

    #[test]
    fn secrets_that_can_be_guessed_are_refused() {
        // A key without a value is read as "~".
        for secret in ["", " null", " short", " 123456789012345", " éééééééé"] {
            let dir = Dir::new();
            let settings = format!("{SETTINGS}\nsecret:{secret}\n");
            fs::write(dir.path(), &settings).unwrap();
            let error = open_error(&dir);
            assert!(error.contains("at least 16 characters"), "{error}");
            assert!(error.contains("config.yml"), "{error}");
            assert_eq!(fs::read_to_string(dir.path()).unwrap(), settings);
        }

        let dir = Dir::new();
        for secret in ["1234567890123456", "a longer secret with ünicode"] {
            fs::write(dir.path(), format!("{SETTINGS}\nsecret: {secret}\n")).unwrap();
            assert_eq!(open(&dir).unwrap().secret, secret);
        }
        let example = format!("{SETTINGS}\nsecret: {EXAMPLE_SECRET}\n");
        fs::write(dir.path(), example).unwrap();
        let error = open_error(&dir);
        assert!(error.contains("documentation"), "{error}");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_replaced() {
        for contents in [
            &b""[..],
            b"port: many\n",
            b"port: 80\nport: 81\n",
            b"port: 80 # \xff\n",
        ] {
            let dir = Dir::new();
            fs::write(dir.path(), contents).unwrap();
            let error = open_error(&dir);
            assert!(error.contains("config.yml"), "{error}");
            assert_eq!(fs::read(dir.path()).unwrap(), contents);
            assert_eq!(dir.files(), 1);
        }

        let dir = Dir::new();
        fs::create_dir(dir.path()).unwrap();
        open_error(&dir);
        assert!(dir.path().is_dir());
        assert_eq!(dir.files(), 1);

        let missing = dir.0.join("missing/config.yml");
        let error = format!("{:#}", Config::open(Some(&missing)).err().unwrap());
        assert!(error.contains("can't write"), "{error}");
        assert!(!missing.exists());
    }

    #[test]
    fn errors_show_no_secrets() {
        for mistake in [
            "telegram: marker",
            "telegram:\n  name: bot\n  token:marker",
            "telegram:\n  - marker",
            "gotify: \"marker, got: marker\"",
            "anilist:\n  client_id: 1\n  client_secret: [marker]",
            "secret: marker marker marker\nsecret: marker marker marker",
        ] {
            let dir = Dir::new();
            fs::write(dir.path(), format!("{SETTINGS}\n{mistake}\n")).unwrap();
            let error = open_error(&dir);
            assert!(!error.contains("marker"), "{error}");
            assert!(
                error.contains("Line: ") || error.contains("`secret`"),
                "{error}"
            );
        }

        // The parser gives no position for numbers.
        for (settings, expected) in [
            ("base_url: a\nport: marker # marker\n", "Line: 2"),
            ("extension:\n  image_timeout_secs: \"marker\"\n", "Line: 2"),
            ("{ port: marker, base_url: a }", "Expected a number"),
        ] {
            let dir = Dir::new();
            fs::write(dir.path(), settings).unwrap();
            let error = open_error(&dir);
            assert!(!error.contains("marker"), "{error}");
            assert!(error.contains(expected), "{error}");
        }
    }
}
