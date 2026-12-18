pub struct Source {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub version: String,
    pub rustc_version: String,
    pub lib_version: String,
    pub icon: String,
    pub has_update: bool,
}

impl From<tanoshi_vm::prelude::SourceMetadata> for Source {
    fn from(s: tanoshi_vm::prelude::SourceMetadata) -> Self {
        Self {
            id: s.id,
            name: s.name,
            url: s.url,
            version: s.version,
            rustc_version: String::new(),
            lib_version: String::new(),
            icon: s.icon,
            has_update: false,
        }
    }
}
