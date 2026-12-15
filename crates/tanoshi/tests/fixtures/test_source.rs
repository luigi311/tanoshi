//! A plugin for tests. They write `<id> <version> <accept|reject> <name>` over
//! `SETTINGS` in the compiled file instead of compiling every variant.

use anyhow::{Result, bail};
use bytes::Bytes;
use tanoshi_lib::prelude::*;

#[used]
static SETTINGS: [u8; 64] = *b"TANOSHI-TEST-SOURCE-SETTINGS....................................";

struct TestSource {
    id: i64,
    version: &'static str,
    accepts_preferences: bool,
    name: String,
    token: Option<String>,
}

impl TestSource {
    fn new() -> Self {
        // Keep the compiler from using the value it knows at build time.
        let settings: &'static [u8; 64] = std::hint::black_box(&SETTINGS);
        let mut settings = std::str::from_utf8(settings).unwrap().trim().splitn(4, ' ');
        Self {
            id: settings.next().unwrap().parse().unwrap(),
            version: settings.next().unwrap(),
            accepts_preferences: settings.next().unwrap() == "accept",
            name: settings.next().unwrap().to_string(),
            token: None,
        }
    }
}

impl Extension for TestSource {
    fn get_source_info(&self) -> SourceInfo {
        SourceInfo {
            id: self.id,
            name: self.name.clone(),
            url: String::new(),
            version: self.version,
            icon: "",
            languages: Lang::All,
            nsfw: false,
        }
    }

    fn set_preferences(&mut self, preferences: Vec<Input>) -> Result<()> {
        if !self.accepts_preferences {
            bail!("unknown preference");
        }
        if let Some(Input::Text { state, .. }) = preferences.into_iter().next() {
            self.token = state;
        }
        Ok(())
    }

    /// The running version and the preference it was given.
    fn get_pages(&self, _path: String) -> Result<Vec<String>> {
        let token = self.token.clone().unwrap_or_default();
        Ok(vec![self.version.to_string(), token])
    }

    fn get_popular_manga(&self, _page: i64) -> Result<Vec<MangaInfo>> {
        bail!("not used")
    }

    fn get_latest_manga(&self, _page: i64) -> Result<Vec<MangaInfo>> {
        bail!("not used")
    }

    fn search_manga(
        &self,
        _page: i64,
        _query: Option<String>,
        _filters: Option<Vec<Input>>,
    ) -> Result<Vec<MangaInfo>> {
        bail!("not used")
    }

    fn get_manga_detail(&self, _path: String) -> Result<MangaInfo> {
        bail!("not used")
    }

    fn get_chapters(&self, _path: String) -> Result<Vec<ChapterInfo>> {
        bail!("not used")
    }

    fn get_image_bytes(&self, _url: String) -> Result<Bytes> {
        bail!("not used")
    }
}

fn register(registrar: &mut dyn PluginRegistrar) {
    registrar.register_function(Box::new(TestSource::new()));
}

tanoshi_lib::export_plugin!(register);
