use std::{
    cmp::Ordering,
    collections::HashMap,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::{anyhow, ensure, Result};
use async_trait::async_trait;
use bytes::Bytes;
use fancy_regex::Regex;
use mime_guess::mime;
use serde::{Deserialize, Serialize};
use tanoshi_lib::prelude::{ChapterInfo, Extension, Input, Lang, MangaInfo, SourceInfo};

use crate::infrastructure::{archive::ArchiveReader, database::Pool};

// list of supported files, other archive may works but no tested
pub static SUPPORTED_FILES: phf::Set<&'static str> = phf::phf_set! {
    "cbz",
    "cbr",
    "cb7"
};

/// The number of chapters that have none in their name. It puts them last.
pub const UNNUMBERED: f64 = 10000.0;

/// The ID of the first local source. Extensions have lower ones.
const FIRST_ID: i64 = 10000;

/// The source ID of each folder, which it keeps when the list changes and
/// while it isn't listed. The first time, the folders get the IDs of their
/// places in the list, which is how they were numbered before.
pub async fn source_ids(pool: &Pool, folders: &[&str]) -> Result<Vec<i64>> {
    // The same folder with or without a leading ./ or a trailing slash.
    let paths: Vec<String> = folders
        .iter()
        .map(|folder| {
            let path: PathBuf = Path::new(folder)
                .components()
                .filter(|part| *part != Component::CurDir)
                .collect();
            let path = if path.as_os_str().is_empty() {
                Path::new(".")
            } else {
                &path
            };
            path.to_string_lossy().into_owned()
        })
        .collect();
    for (index, path) in paths.iter().enumerate() {
        ensure!(
            !paths[..index].contains(path),
            "local_path lists {path} more than once"
        );
    }

    let mut tx = pool.write().begin().await?;
    let mut ids = Vec::with_capacity(paths.len());
    for path in &paths {
        let known: Option<i64> = sqlx::query_scalar("SELECT id FROM local_source WHERE path = ?")
            .bind(path)
            .fetch_optional(&mut *tx)
            .await?;
        let id = match known {
            Some(id) => id,
            None => {
                // The first time, this numbers the folders in list order.
                let id: i64 =
                    sqlx::query_scalar("SELECT COALESCE(MAX(id) + 1, ?) FROM local_source")
                        .bind(FIRST_ID)
                        .fetch_one(&mut *tx)
                        .await?;
                sqlx::query("INSERT INTO local_source (id, path) VALUES (?, ?)")
                    .bind(id)
                    .bind(path)
                    .execute(&mut *tx)
                    .await?;
                id
            }
        };
        ids.push(id);
    }
    tx.commit().await?;

    Ok(ids)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalMangaInfo {
    pub title: Option<String>,
    pub author: Option<Vec<String>>,
    pub genre: Option<Vec<String>>,
    pub status: Option<String>,
    pub description: Option<String>,
    pub cover_path: Option<String>,
}

pub struct Local {
    id: i64,
    name: String,
    path: PathBuf,
}

impl Local {
    pub fn new<P: AsRef<Path>>(id: i64, name: String, path: P) -> Self {
        let path = PathBuf::new().join(path);
        Self { id, name, path }
    }

    /// Paths come from users, so only accept those inside this source's folder.
    /// Links in the folder are followed, as its owner put them there.
    fn resolve(&self, path: String) -> Result<PathBuf> {
        let path = PathBuf::from(path);
        let is_inside = path.strip_prefix(&self.path).is_ok_and(|rest| {
            rest.components()
                .all(|part| matches!(part, Component::Normal(_)))
        });
        ensure!(is_inside, "path is not in the folder of {}", self.name);

        Ok(path)
    }
}

/// macOS puts a `._` file beside each file on other disks and in archives. It
/// has the same extension, but isn't an image or an archive.
fn is_macos_sidecar(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"._"))
}

pub fn is_image(path: &Path) -> bool {
    mime_guess::from_path(path)
        .first()
        .is_some_and(|mime| mime.type_() == mime::IMAGE)
        && !is_macos_sidecar(path)
}

fn is_archive(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| SUPPORTED_FILES.contains(extension.to_ascii_lowercase().as_str()))
        && !is_macos_sidecar(path)
}

/// Titles and chapters are folders or archives.
fn is_folder_or_archive(path: &Path) -> bool {
    path.is_dir() || is_archive(path)
}

/// Compares names like a person would: 9 comes before 10, and case only matters
/// for names that are the same otherwise.
fn compare_names(a: &str, b: &str) -> Ordering {
    name_parts(&a.to_lowercase())
        .cmp(name_parts(&b.to_lowercase()))
        .then_with(|| a.cmp(b))
}

/// Splits a name in characters and numbers. A number is a '0' with its length
/// and digits, so that the longer one is greater whatever its size.
fn name_parts(name: &str) -> impl Iterator<Item = (char, usize, &str)> {
    let mut rest = name;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let text = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        let digits = &rest[..rest.len() - text.len()];
        if digits.is_empty() {
            rest = &rest[first.len_utf8()..];
            return Some((first, 0, ""));
        }
        rest = text;
        let number = digits.trim_start_matches('0');
        Some(('0', number.len(), number))
    })
}

/// Lists a folder in the same order each time.
fn read_dir_sorted(path: &Path) -> Result<Vec<PathBuf>> {
    // A part of the folder would look like the rest was removed.
    let mut entries = path
        .read_dir()?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by(|a, b| {
        let [a, b] = [a, b].map(|path| path.file_name().unwrap_or_default().to_string_lossy());
        compare_names(&a, &b)
    });
    Ok(entries)
}

fn first_page(path: &Path) -> Result<Option<String>> {
    if path.is_dir() {
        return Ok(images_in_dir(path)?.next());
    }
    let pages = get_pages_from_archive(path)?;
    Ok(pages.into_iter().min_by(|a, b| compare_names(a, b)))
}

/// The first page of the first chapter that has one.
fn find_cover_url(path: &Path) -> Option<String> {
    let chapters = if path.is_dir() {
        read_dir_sorted(path).ok()?
    } else {
        vec![path.to_path_buf()]
    };

    chapters
        .iter()
        .filter(|path| is_folder_or_archive(path))
        .find_map(|path| {
            first_page(path)
                .inspect_err(|e| error!("error open {}, reason {e}", path.display()))
                .ok()?
        })
}

// find details from an archvie
fn find_details_from_archive(path: &Path) -> Option<Vec<u8>> {
    ArchiveReader::open(path)
        .and_then(|mut archive| archive.read_file("details.json"))
        .ok()
}

// find first image from a directory
fn find_details_from_dir(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path.join("details.json")).ok()
}

fn find_details(path: &Path) -> Option<Vec<u8>> {
    if path.is_dir() {
        find_details_from_dir(path)
    } else if path.is_file() {
        find_details_from_archive(path)
    } else {
        None
    }
}

/// Splits the path of an archive's entry, as made by joining the two.
fn split_archive_path(path: &str) -> Option<(&str, &str)> {
    path.match_indices(['/', '\\']).find_map(|(index, _)| {
        let archive = Path::new(&path[..index]);
        (is_archive(archive) && archive.is_file()).then(|| (&path[..index], &path[index + 1..]))
    })
}

/// Reads an entry from an archive, given a path from [`get_pages_from_archive`].
pub fn read_from_archive(path: &str) -> Result<Vec<u8>> {
    let (archive, entry) =
        split_archive_path(path).ok_or_else(|| anyhow!("{path} is not in an archive"))?;

    ArchiveReader::open(archive)?.read_file(entry)
}

pub fn get_pages_from_archive(path: &Path) -> Result<Vec<String>, anyhow::Error> {
    let mut archive = ArchiveReader::open(path)?;
    match archive.list_files() {
        Ok(files) => {
            let pages = files
                .into_iter()
                .filter(|p| is_image(Path::new(p)))
                .map(|p| path.join(p).display().to_string())
                .collect();
            Ok(pages)
        }
        Err(e) => Err(anyhow::anyhow!("{e}")),
    }
}

fn images_in_dir(path: &Path) -> Result<impl Iterator<Item = String>> {
    let images = read_dir_sorted(path)?
        .into_iter()
        .filter(|path| is_image(path) && path.is_file())
        .map(|path| path.display().to_string());
    Ok(images)
}

fn map_entry_to_chapter(source_id: i64, path: &Path) -> Option<ChapterInfo> {
    let modified = match path
        .metadata()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
    {
        Some(modified) => modified.as_secs(),
        None => {
            return None;
        }
    };
    let Ok(number_re) = Regex::new(
        r"(?i)(?<=v)(\d+)|(?<=volume)\s*(\d+)|(?<=vol)\s*(\d+)|(?<=\s)(\d+)|(\d+)",
    ) else {
        return None;
    };
    let file_name = path.file_stem()?.to_string_lossy().to_string();
    let number = match number_re.find(&file_name).ok().and_then(|m| m) {
        Some(mat) => mat.as_str().parse().unwrap_or(0_f64),
        None => UNNUMBERED,
    };

    Some(ChapterInfo {
        source_id,
        title: file_name,
        path: format!("{}", path.display()),
        number,
        scanlator: None,
        uploaded: modified as i64,
    })
}

#[async_trait]
impl Extension for Local {
    fn get_source_info(&self) -> SourceInfo {
        SourceInfo {
            id: self.id,
            name: self.name.clone(),
            url: format!("{}", self.path.display()),
            version: "0.0.0",
            icon: "/icons/192.png",
            languages: Lang::All,
            nsfw: false,
        }
    }

    fn filter_list(&self) -> Vec<Input> {
        vec![]
    }

    fn headers(&self) -> HashMap<String, String> {
        HashMap::new()
    }

    fn get_preferences(&self) -> Result<Vec<Input>> {
        Ok(vec![])
    }

    fn set_preferences(&mut self, _: Vec<Input>) -> Result<()> {
        Ok(())
    }

    fn get_popular_manga(&self, page: i64) -> Result<Vec<MangaInfo>> {
        self.search_manga(page, None, None)
    }

    fn get_latest_manga(&self, page: i64) -> Result<Vec<MangaInfo>> {
        self.search_manga(page, None, None)
    }

    fn search_manga(
        &self,
        page: i64,
        query: Option<String>,
        _filters: Option<Vec<Input>>,
    ) -> Result<Vec<MangaInfo>> {
        let id = self.id;
        let offset = (page - 1) * 20;
        let keyword = query.map(|keyword| keyword.to_lowercase());

        let manga = read_dir_sorted(&self.path)?
            .into_iter()
            .filter(|path| is_folder_or_archive(path))
            .filter(|path| {
                let title = path.file_stem().unwrap_or_default().to_string_lossy();
                keyword
                    .as_ref()
                    .is_none_or(|keyword| title.to_lowercase().contains(keyword))
            })
            .skip(offset as _)
            .take(20)
            .map(|path| MangaInfo {
                source_id: id,
                title: path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
                author: vec![],
                genre: vec![],
                status: None,
                description: None,
                path: path.to_string_lossy().to_string(),
                cover_url: find_cover_url(&path).unwrap_or_default(),
            })
            .collect::<Vec<_>>();

        Ok(manga)
    }

    fn get_manga_detail(&self, path: String) -> Result<MangaInfo> {
        let id = self.id;
        let path = self.resolve(path)?;

        let title = path
            .file_stem()
            .map_or(String::new(), |s| s.to_string_lossy().to_string());

        let cover_url = find_cover_url(&path).unwrap_or_default();

        let mut manga = MangaInfo {
            source_id: id,
            title: title.clone(),
            author: vec![],
            genre: vec![],
            status: Some(String::new()),
            description: Some(title),
            path: path.display().to_string(),
            cover_url,
        };

        if let Some(info) = find_details(&path)
            .and_then(|object| serde_json::from_slice::<LocalMangaInfo>(&object).ok())
        {
            if let Some(title) = info.title {
                manga.title = title;
            }
            if let Some(cover_path) = info.cover_path {
                manga.cover_url = path.join(cover_path).display().to_string();
            }
            if let Some(author) = info.author {
                manga.author = author;
            }
            if let Some(genre) = info.genre {
                manga.genre = genre;
            }
            if let Some(description) = info.description {
                manga.description = Some(description);
            }
        }

        Ok(manga)
    }

    fn get_chapters(&self, path: String) -> Result<Vec<ChapterInfo>> {
        let source_id = self.id;
        let path = self.resolve(path)?;
        if path.is_file()
            && let Some(data) = map_entry_to_chapter(source_id, &path)
        {
            return Ok(vec![data]);
        }

        let mut data: Vec<ChapterInfo> = read_dir_sorted(&path)?
            .into_iter()
            .filter(|path| is_folder_or_archive(path))
            .filter_map(|entry| map_entry_to_chapter(source_id, &entry))
            .collect();

        data.sort_by(|a, b| a.number.total_cmp(&b.number));
        data.reverse();

        Ok(data)
    }

    fn get_pages(&self, filename: String) -> Result<Vec<String>> {
        let path = self.resolve(filename)?;
        if path.is_dir() {
            return Ok(images_in_dir(&path)?.collect());
        }
        ensure!(path.is_file(), "filename neither file or dir");

        let mut pages = get_pages_from_archive(&path)?;
        pages.sort_by(|a, b| compare_names(a, b));

        Ok(pages)
    }

    fn get_image_bytes(&self, path: String) -> Result<Bytes> {
        // Covers come from details.json too, which can name any file.
        let file = self.resolve(path.clone())?;
        let data = if file.is_file() {
            std::fs::read(file)?
        } else {
            read_from_archive(&path)?
        };

        Ok(data.into())
    }
}

#[cfg(test)]
mod test {
    use std::{collections::HashSet, iter::FromIterator};

    use super::*;

    #[tokio::test]
    async fn folders_keep_their_ids_when_the_list_changes() {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-local-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let database = dir.join("tanoshi.db");
        let pool =
            crate::infrastructure::database::establish_connection(database.to_str().unwrap(), true)
                .await
                .unwrap();
        let ids = async |folders: &[&str]| source_ids(&pool, folders).await;

        // As they were numbered before.
        assert_eq!(ids(&["/a", "/b/"]).await.unwrap(), [10000, 10001]);
        // Moved, and one added before them.
        assert_eq!(
            ids(&["/c", "/b", "/a"]).await.unwrap(),
            [10002, 10001, 10000]
        );
        // Left out for a while.
        assert_eq!(ids(&["/a", "/c"]).await.unwrap(), [10000, 10002]);
        assert_eq!(ids(&["/d", "/b"]).await.unwrap(), [10003, 10001]);
        let error = ids(&["a", "./a/"]).await.unwrap_err();
        assert_eq!(error.to_string(), "local_path lists a more than once");
        let error = ids(&[".", "./"]).await.unwrap_err();
        assert_eq!(error.to_string(), "local_path lists . more than once");

        pool.close().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_paths_in_the_folder_are_read() {
        let dir = std::env::temp_dir().join(format!("tanoshi-local-{:016x}", rand::random::<u64>()));
        let chapter = dir.join("manga/Title/Chapter 1");
        std::fs::create_dir_all(&chapter).unwrap();
        std::fs::create_dir_all(dir.join("manga-private/Chapter 1")).unwrap();
        std::fs::write(chapter.join("1.jpg"), "page").unwrap();
        std::fs::write(dir.join("config.yml"), "secret").unwrap();
        let local = Local::new(1, "Local".to_string(), dir.join("manga"));
        let read = |path: &Path| {
            let path = path.display().to_string();
            [
                local.get_manga_detail(path.clone()).is_ok(),
                local.get_chapters(path.clone()).is_ok(),
                local.get_pages(path).is_ok(),
            ]
        };

        assert_eq!(read(&dir.join("manga/Title")), [true; 3]);
        assert_eq!(read(&chapter), [true; 3]);
        for outside in [
            dir.clone(),
            dir.join("manga-private"),
            dir.join("manga/.."),
            dir.join("manga/Title/../../manga-private"),
            PathBuf::from("Title"),
            PathBuf::new(),
        ] {
            assert_eq!(read(&outside), [false; 3], "{}", outside.display());
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_images_in_the_folder_are_read() {
        let dir = std::env::temp_dir().join(format!("tanoshi-local-{:016x}", rand::random::<u64>()));
        // A folder can be named like an archive.
        let title = dir.join("manga/Title.cbz");
        std::fs::create_dir_all(&title).unwrap();
        std::fs::write(title.join("1.jpg"), "page").unwrap();
        let secret = dir.join("config.yml");
        std::fs::write(&secret, "secret").unwrap();
        let archive = Path::new("../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz");
        for folder in [&title, &dir] {
            std::fs::copy(archive, folder.join("2.cbz")).unwrap();
        }
        let local = Local::new(1, "Local".to_string(), dir.join("manga"));
        let read = |path: &Path| local.get_image_bytes(path.display().to_string());

        assert_eq!(read(&title.join("1.jpg")).unwrap(), "page");
        let page = title.join("2.cbz").join("SPA00401.JPG");
        assert!(read(&page).unwrap().starts_with(&[0xff, 0xd8]));
        for refused in [
            secret.clone(),
            title.join("../../config.yml"),
            dir.join("2.cbz").join("SPA00401.JPG"),
            title.join("2.cbz").join("missing.jpg"),
            title.join("missing.jpg"),
            title.clone(),
            PathBuf::from("/images/cover-placeholder.jpg"),
            PathBuf::new(),
        ] {
            assert!(read(&refused).is_err(), "{}", refused.display());
        }

        // A book from elsewhere can't make another file its cover.
        for cover in [secret.display().to_string(), "../../config.yml".into()] {
            let details = serde_json::json!({ "cover_path": cover }).to_string();
            std::fs::write(title.join("details.json"), details).unwrap();
            let manga = local.get_manga_detail(title.display().to_string()).unwrap();
            assert!(read(Path::new(&manga.cover_url)).is_err(), "{cover}");
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_are_compared_like_a_person_would() {
        let names = [
            "1.jpg",
            "2.jpg",
            "010.jpg",
            "10.jpg",
            "12.jpg",
            "100.jpg",
            "20240101120000.jpg",
            "99999999999999999999999.jpg",
            "a.jpg",
            "B.jpg",
            "b.jpg",
            "b2.jpg",
            "b10.jpg",
            "é.jpg",
        ];
        for (i, a) in names.iter().enumerate() {
            for (j, b) in names.iter().enumerate() {
                assert_eq!(compare_names(a, b), i.cmp(&j), "{a} {b}");
            }
        }
    }

    #[test]
    fn pages_are_images_in_order() {
        let dir = std::env::temp_dir().join(format!("tanoshi-local-{:016x}", rand::random::<u64>()));
        let chapter = dir.join("Title").join("1");
        std::fs::create_dir_all(chapter.join("folder.jpg")).unwrap();
        for file in [".DS_Store", "._1.png", "0.txt", "ComicInfo.xml", "notes.txt"] {
            std::fs::write(chapter.join(file), "").unwrap();
        }
        let pages: Vec<_> = (1..=300).map(|page| format!("{page}.PNG")).collect();
        for page in &pages {
            std::fs::write(chapter.join(page), "").unwrap();
        }
        // The same in an archive, in the order of the folder.
        let mut archive = zip::ZipWriter::new(std::fs::File::create(dir.join("Book.CBZ")).unwrap());
        for file in chapter.read_dir().unwrap() {
            let name = file.unwrap().file_name().into_string().unwrap();
            let options = zip::write::SimpleFileOptions::default();
            if name != "folder.jpg" {
                archive.start_file(name, options).unwrap();
            }
        }
        archive.finish().unwrap();

        let local = Local::new(1, "Local".to_string(), &dir);
        for (title, chapter) in [("Title", chapter), ("Book.CBZ", dir.join("Book.CBZ"))] {
            let want: Vec<_> = pages
                .iter()
                .map(|page| chapter.join(page).display().to_string())
                .collect();
            let path = |path: &Path| path.display().to_string();
            assert_eq!(local.get_pages(path(&chapter)).unwrap(), want);
            assert!(local.get_image_bytes(want[0].clone()).is_ok());
            let manga = local.get_manga_detail(path(&dir.join(title))).unwrap();
            assert_eq!(manga.cover_url, want[0]);
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn titles_are_listed_in_order() {
        let dir = std::env::temp_dir().join(format!("tanoshi-local-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        for file in ["notes.txt", "._Title 1.CBZ"] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        let titles: Vec<_> = (1..=45).map(|number| format!("Title {number}")).collect();
        for (index, title) in titles.iter().enumerate() {
            match index % 3 {
                0 => std::fs::create_dir(dir.join(title)).unwrap(),
                1 => std::fs::write(dir.join(format!("{title}.CBZ")), "").unwrap(),
                _ => std::fs::write(dir.join(format!("{title}.cbz")), "").unwrap(),
            }
        }

        let local = Local::new(1, "Local".to_string(), &dir);
        let search = |page, query: Option<&str>| -> Vec<_> {
            let manga = local.search_manga(page, query.map(str::to_string), None);
            manga.unwrap().into_iter().map(|manga| manga.title).collect()
        };
        assert_eq!([1, 2, 3, 4].map(|page| search(page, None)).concat(), titles);
        assert_eq!(search(1, Some("tITLE 4")), [&titles[3..4], &titles[39..]].concat());
        assert!(search(1, Some("cbz")).is_empty());

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn test_positive_get_popular_manga() {
        let local = Local::new(1, "Local".to_string(), "../../test/data/manga");
        let manga = local.get_popular_manga(1);

        if let Ok(data) = manga {
            assert_eq!(data.len(), 3);

            let path_set: HashSet<String> = HashSet::from_iter(data.iter().map(|a| a.path.clone()));
            #[cfg(target_family = "windows")]
            let want_path_set = HashSet::from_iter(vec![
                "../../test/data/manga\\Space_Adventures_004__c2c__diff_ver.cbz".to_string(),
                "../../test/data/manga\\Space Adventures".to_string(),
                "../../test/data/manga\\Super Duck".to_string(),
            ]);
            #[cfg(target_family = "unix")]
            let want_path_set = HashSet::from_iter(vec![
                "../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz".to_string(),
                "../../test/data/manga/Space Adventures".to_string(),
                "../../test/data/manga/Super Duck".to_string(),
            ]);

            assert_eq!(path_set, want_path_set);

            let title_set: HashSet<String> =
                HashSet::from_iter(data.iter().map(|a| a.title.clone()));
            let want_title_set = HashSet::from_iter(vec![
                "Space Adventures".to_string(),
                "Space_Adventures_004__c2c__diff_ver".to_string(),
                "Super Duck".to_string(),
            ]);

            assert_eq!(title_set, want_title_set);
        }
    }

    #[tokio::test]
    async fn test_negative_get_popular_manga() {
        let local = Local::new(1, "Local".to_string(), "../../test/data/not_manga");
        let manga = local.get_popular_manga(1);

        assert!(manga.is_err());
    }

    #[tokio::test]
    async fn test_positive_get_popular_manga_with_page() {
        let local = Local::new(1, "Local".to_string(), "../../test/data/manga");
        let manga = local.get_popular_manga(2);

        assert!(manga.is_ok());
        assert_eq!(manga.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn test_get_manga_detail_single_archive() {
        let local = Local::new(1, "Local".to_string(), "../../test/data/manga");
        #[cfg(target_family = "windows")]
        let manga = local.get_manga_detail(
            "../../test/data/manga\\Space_Adventures_004__c2c__diff_ver.cbz".to_string(),
        );
        #[cfg(target_family = "unix")]
        let manga = local.get_manga_detail(
            "../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz".to_string(),
        );

        assert!(manga.is_ok());

        if let Ok(data) = manga {
            assert_eq!(data.source_id, 1);
            assert_eq!(data.title, "Space_Adventures_004__c2c__diff_ver");
            #[cfg(target_family = "windows")]
            assert_eq!(
                data.cover_url,
                "../../test/data/manga\\Space_Adventures_004__c2c__diff_ver.cbz\\SPA00401.JPG"
            );
            #[cfg(target_family = "unix")]
            assert_eq!(
                data.cover_url,
                "../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz/SPA00401.JPG"
            );
        }
    }

    #[tokio::test]
    async fn test_get_manga_detail() {
        let local = Local::new(1, "Local".to_string(), "../../test/data/manga");
        #[cfg(target_family = "windows")]
        let manga = local.get_manga_detail("../../test/data/manga\\Super Duck".to_string());
        #[cfg(target_family = "unix")]
        let manga = local.get_manga_detail("../../test/data/manga/Super Duck".to_string());

        assert!(manga.is_ok());

        if let Ok(data) = manga {
            assert_eq!(data.source_id, 1);
            assert_eq!(data.title, "Super Duck");
            assert_eq!(data.description, Some("Super Duck is the greatest hero of Ducktropolis. Brash, arrogant and virtually unbeatable, he’s defeated all threats to the city and routinely foils the schemes of his greatest rival, criminal genius and corporate billionaire Dapper Duck. But now, three years later, Super Duck has fallen on hard times. Down on his luck and with his superheroing days a distant memory, he is reduced to appearing at comic conventions for measly appearance fees. So when he’s approached by a rival of Dapper to be his personal bodyguard/accompany him on his many adventures, Supe has to decide if he’s ready to don his cape once more in this series for mature readers!".to_string()));
            #[cfg(target_family = "windows")]
            assert_eq!(
                data.cover_url,
                "../../test/data/manga\\Super Duck\\super_duck_1/duck01.jpg"
            );
            #[cfg(target_family = "unix")]
            assert_eq!(
                data.cover_url,
                "../../test/data/manga/Super Duck/super_duck_1/duck01.jpg"
            );
        }
    }

    #[tokio::test]
    async fn test_single_chapter_manga_get_chapters() {
        let local = Local::new(1, "Local".to_string(), "../../test/data/manga");
        #[cfg(target_family = "windows")]
        let chapter = local.get_chapters(
            "../../test/data/manga\\Space_Adventures_004__c2c__diff_ver.cbz".to_string(),
        );
        #[cfg(target_family = "unix")]
        let chapter = local.get_chapters(
            "../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz".to_string(),
        );

        assert!(chapter.is_ok());

        if let Ok(data) = chapter {
            assert_eq!(data.len(), 1);

            assert_eq!(data[0].source_id, 1);
            assert_eq!(data[0].title, "Space_Adventures_004__c2c__diff_ver");
            #[cfg(target_family = "windows")]
            assert_eq!(
                data[0].path,
                "../../test/data/manga\\Space_Adventures_004__c2c__diff_ver.cbz"
            );
            #[cfg(target_family = "unix")]
            assert_eq!(
                data[0].path,
                "../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz"
            );
        }
    }

    #[tokio::test]
    async fn test_manga_get_chapters() {
        let local = Local::new(1, "Local".to_string(), "../../test/data/manga");
        #[cfg(target_family = "windows")]
        let chapter = local.get_chapters("../../test/data/manga\\Space Adventures".to_string());
        #[cfg(target_family = "unix")]
        let chapter = local.get_chapters("../../test/data/manga/Space Adventures".to_string());

        assert!(chapter.is_ok());

        if let Ok(data) = chapter {
            assert_eq!(data.len(), 2);

            assert_eq!(data[0].source_id, 1);
            assert_eq!(data[0].number, 4.0_f64);
            assert_eq!(data[0].title, "Space_Adventures_004__c2c__diff_ver");
            #[cfg(target_family = "windows")]
            assert_eq!(
                data[0].path,
                "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver"
            );
            #[cfg(target_family = "unix")]
            assert_eq!(
                data[0].path,
                "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver"
            );

            assert_eq!(data[1].source_id, 1);
            assert_eq!(data[1].number, 1.0_f64);
            assert_eq!(data[1].title, "Space_Adventures_001__c2c__diff_ver");
            #[cfg(target_family = "windows")]
            assert_eq!(
                data[1].path,
                "../../test/data/manga\\Space Adventures\\Space_Adventures_001__c2c__diff_ver.cbz"
            );
            #[cfg(target_family = "unix")]
            assert_eq!(
                data[1].path,
                "../../test/data/manga/Space Adventures/Space_Adventures_001__c2c__diff_ver.cbz"
            );
        }
    }

    #[tokio::test]
    async fn test_archive_get_pages() {
        let local = Local::new(1, "Local".to_string(), "../../test/data/manga");
        #[cfg(target_family = "windows")]
        let pages = local.get_pages(
            "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver"
                .to_string(),
        );
        #[cfg(target_family = "unix")]
        let pages = local.get_pages(
            "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver"
                .to_string(),
        );

        assert!(pages.is_ok());

        if let Ok(data) = pages {
            assert_eq!(data.len(), 36);

            #[cfg(target_family = "windows")]
            {
                assert_eq!(data[0], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00401.JPG");
                assert_eq!(data[1], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00402.JPG");
                assert_eq!(data[2], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00403.JPG");
                assert_eq!(data[3], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00404.JPG");
                assert_eq!(data[4], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00405.JPG");
                assert_eq!(data[5], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00406.JPG");
                assert_eq!(data[6], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00407.JPG");
                assert_eq!(data[7], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00408.JPG");
                assert_eq!(data[8], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00409.JPG");
                assert_eq!(data[9], "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00410.JPG");
                assert_eq!(
                    data[10],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00411.JPG"
                );
                assert_eq!(
                    data[11],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00412.JPG"
                );
                assert_eq!(
                    data[12],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00413.JPG"
                );
                assert_eq!(
                    data[13],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00414.JPG"
                );
                assert_eq!(
                    data[14],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00415.JPG"
                );
                assert_eq!(
                    data[15],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00416.JPG"
                );
                assert_eq!(
                    data[16],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00417.JPG"
                );
                assert_eq!(
                    data[17],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00418.JPG"
                );
                assert_eq!(
                    data[18],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00419.JPG"
                );
                assert_eq!(
                    data[19],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00420.JPG"
                );
                assert_eq!(
                    data[20],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00421.JPG"
                );
                assert_eq!(
                    data[21],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00422.JPG"
                );
                assert_eq!(
                    data[22],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00423.JPG"
                );
                assert_eq!(
                    data[23],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00424.JPG"
                );
                assert_eq!(
                    data[24],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00425.JPG"
                );
                assert_eq!(
                    data[25],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00426.JPG"
                );
                assert_eq!(
                    data[26],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00427.JPG"
                );
                assert_eq!(
                    data[27],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00428.JPG"
                );
                assert_eq!(
                    data[28],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00429.JPG"
                );
                assert_eq!(
                    data[29],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00430.JPG"
                );
                assert_eq!(
                    data[30],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00431.JPG"
                );
                assert_eq!(
                    data[31],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00432.JPG"
                );
                assert_eq!(
                    data[32],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00433.JPG"
                );
                assert_eq!(
                    data[33],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00434.JPG"
                );
                assert_eq!(
                    data[34],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00435.JPG"
                );
                assert_eq!(
                    data[35],
                    "../../test/data/manga\\Space Adventures\\Space_Adventures_004__c2c__diff_ver\\SPA00436.JPG"
                );
            }

            #[cfg(target_family = "unix")]
            {
                assert_eq!(data[0], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00401.JPG");
                assert_eq!(data[1], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00402.JPG");
                assert_eq!(data[2], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00403.JPG");
                assert_eq!(data[3], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00404.JPG");
                assert_eq!(data[4], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00405.JPG");
                assert_eq!(data[5], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00406.JPG");
                assert_eq!(data[6], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00407.JPG");
                assert_eq!(data[7], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00408.JPG");
                assert_eq!(data[8], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00409.JPG");
                assert_eq!(data[9], "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00410.JPG");
                assert_eq!(
                    data[10],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00411.JPG"
                );
                assert_eq!(
                    data[11],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00412.JPG"
                );
                assert_eq!(
                    data[12],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00413.JPG"
                );
                assert_eq!(
                    data[13],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00414.JPG"
                );
                assert_eq!(
                    data[14],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00415.JPG"
                );
                assert_eq!(
                    data[15],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00416.JPG"
                );
                assert_eq!(
                    data[16],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00417.JPG"
                );
                assert_eq!(
                    data[17],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00418.JPG"
                );
                assert_eq!(
                    data[18],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00419.JPG"
                );
                assert_eq!(
                    data[19],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00420.JPG"
                );
                assert_eq!(
                    data[20],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00421.JPG"
                );
                assert_eq!(
                    data[21],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00422.JPG"
                );
                assert_eq!(
                    data[22],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00423.JPG"
                );
                assert_eq!(
                    data[23],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00424.JPG"
                );
                assert_eq!(
                    data[24],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00425.JPG"
                );
                assert_eq!(
                    data[25],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00426.JPG"
                );
                assert_eq!(
                    data[26],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00427.JPG"
                );
                assert_eq!(
                    data[27],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00428.JPG"
                );
                assert_eq!(
                    data[28],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00429.JPG"
                );
                assert_eq!(
                    data[29],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00430.JPG"
                );
                assert_eq!(
                    data[30],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00431.JPG"
                );
                assert_eq!(
                    data[31],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00432.JPG"
                );
                assert_eq!(
                    data[32],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00433.JPG"
                );
                assert_eq!(
                    data[33],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00434.JPG"
                );
                assert_eq!(
                    data[34],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00435.JPG"
                );
                assert_eq!(
                    data[35],
                    "../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver/SPA00436.JPG"
                );
            }
        }
    }
}
