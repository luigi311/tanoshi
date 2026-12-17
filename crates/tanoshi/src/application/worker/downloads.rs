use crate::{
    domain::{
        entities::{
            chapter::Chapter,
            download::{DownloadQueue, DownloadQueueEntry},
            manga::Manga,
        },
        repositories::{
            chapter::ChapterRepository, download::DownloadRepository, library::LibraryRepository,
            manga::MangaRepository,
        },
    },
    infrastructure::{
        domain::repositories::user::UserRepositoryImpl,
        local::{self, LocalMangaInfo},
        notification::Notification,
    },
};
use anyhow::{Result, anyhow};
use bytes::Bytes;
use chrono::Utc;
use reqwest::Url;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use tanoshi_vm::extension::{ExtensionManager, RequestPriority};
use zip::{ZipArchive, ZipWriter, result::ZipError, write::SimpleFileOptions};

use tokio::{
    fs as async_fs,
    sync::mpsc::{UnboundedReceiver, UnboundedSender},
    task::{JoinHandle, spawn_blocking},
    time::{Duration, Instant, sleep, sleep_until},
};

use super::updates::ChapterUpdateReceiver;

#[cfg(test)]
#[path = "downloads_tests.rs"]
mod tests;

pub type DownloadSender = UnboundedSender<Command>;
type DownloadReceiver = UnboundedReceiver<Command>;

const MAX_RETRIES: usize = 3;
// Tests don't wait as long.
const RETRY_DELAY: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 3_000 });
const QUEUE_RETRY_DELAY: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 30_000 });
/// In bytes, the limit on most filesystems.
const MAX_FILENAME_LEN: usize = 255;

/// Strip characters that are invalid in file names on common filesystems.
fn sanitize_filename(name: &str) -> String {
    name.replace(&['\\', '/', ':', '*', '?', '\"', '<', '>', '|'][..], "")
}

/// The archive's file name, or the name used until it is complete. The chapter
/// ID keeps apart chapters with the same number and title, and those whose
/// titles only differ in characters that were stripped.
fn archive_name(chapter_title: &str, chapter_id: i64, temporary: bool) -> String {
    let suffix = format!(
        " [{chapter_id}]{}.cbz",
        if temporary { ".temp" } else { "" }
    );
    // Shorten by the longest suffix, so both names are cut at the same place.
    let mut end = MAX_FILENAME_LEN - format!(" [{chapter_id}].temp.cbz").len();
    end = chapter_title.floor_char_boundary(end);
    format!("{}{suffix}", &chapter_title[..end])
}

/// What the names of all versions of a page start with.
fn page_prefix(rank: i64) -> String {
    format!("{rank:04}_")
}

const MAX_PAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;

/// Decode one frame at a time and bound the total work even for tiny frames.
fn validate_frames(frames: image::Frames<'_>, mut budget: image::Limits) -> Result<()> {
    let mut count = 0;
    for frame in frames {
        count += 1;
        anyhow::ensure!(count <= 4096, "too many image frames");
        budget.reserve_usize(frame?.buffer().as_raw().len())?;
    }
    anyhow::ensure!(count > 0, "image has no frames");
    Ok(())
}

/// Decode before writing so a plausible header on a truncated response
/// cannot replace a working download. Keep the original bytes in the CBZ.
fn image_extension(data: &[u8]) -> Result<&'static str> {
    use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

    anyhow::ensure!(data.len() <= MAX_PAGE_BYTES, "page exceeds 64 MiB");
    if data.trim_ascii_start().starts_with(b"<") {
        let xml = std::str::from_utf8(data)?;
        // Accept SVG DOCTYPE declarations without loading external resources
        // or expanding user-defined entities.
        let options = roxmltree::ParsingOptions {
            allow_dtd: !xml.contains("<!ENTITY"),
            entity_resolver: None,
            nodes_limit: 250_000,
        };
        let svg = roxmltree::Document::parse_with_options(xml, options)?;
        anyhow::ensure!(
            svg.root_element().tag_name().name() == "svg",
            "expected SVG"
        );
        return Ok("svg");
    }

    let format = image::guess_format(data)?;
    if format == ImageFormat::Jpeg {
        // The image crate deliberately decodes partial JPEG scans for display.
        // Require a complete scan before replacing a working archive.
        use zune_jpeg::{
            JpegDecoder,
            zune_core::{bytestream::ZCursor, options::DecoderOptions},
        };
        let options = DecoderOptions::default()
            .set_strict_mode(true)
            .set_max_width(u16::MAX as usize)
            .set_max_height(u16::MAX as usize);
        let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
        decoder.decode_headers()?;
        anyhow::ensure!(
            decoder
                .output_buffer_size()
                .is_some_and(|n| n <= MAX_DECODED_BYTES),
            "JPEG dimensions too large"
        );
        decoder.decode()?;
    } else if format == ImageFormat::Avif {
        let avif = avif_parse::read_avif(&mut &data[..])?;
        avif_decode::Decoder::new(1, 32 * 1024 * 1024)?.decode(
            &avif.primary_item,
            avif.alpha_item.as_deref(),
            avif.premultiplied_alpha,
        )?;
    } else {
        let input = std::io::Cursor::new(data);
        let mut limits = Limits::default();
        limits.max_alloc = Some(MAX_DECODED_BYTES as u64);
        match format {
            ImageFormat::Gif => {
                let mut decoder = image::codecs::gif::GifDecoder::new(input)?;
                decoder.set_limits(limits.clone())?;
                validate_frames(decoder.into_frames(), limits)?;
            }
            ImageFormat::Png => {
                // Validate the original samples, including 16-bit APNG frames.
                // No compositing or conversion to an 8-bit display buffer is needed.
                let mut png = png::Decoder::new_with_limits(
                    input,
                    png::Limits {
                        bytes: MAX_DECODED_BYTES,
                    },
                )
                .read_info()?;
                let info = png.info();
                let frames = match info.animation_control {
                    // A separate default image is not counted in acTL.
                    Some(animation) => {
                        u64::from(animation.num_frames) + u64::from(info.frame_control.is_none())
                    }
                    None => 1,
                };
                anyhow::ensure!((1..=4096).contains(&frames), "invalid PNG frame count");
                let size = png
                    .output_buffer_size()
                    .ok_or_else(|| anyhow!("PNG dimensions too large"))?;
                limits.reserve((size as u64).saturating_mul(frames))?;
                let mut buffer = vec![0; size];
                for _ in 0..frames {
                    png.next_frame(&mut buffer)?;
                }
                png.finish()?;
            }
            ImageFormat::WebP => {
                let decoder = image::codecs::webp::WebPDecoder::new(input)?;
                if decoder.has_animation() {
                    // A truncated file can end before the next frame header.
                    let riff_size = u32::from_le_bytes(data[4..8].try_into().unwrap());
                    anyhow::ensure!(
                        u64::from(riff_size) + 8 <= data.len() as u64,
                        "truncated WebP"
                    );
                    // The WebP frame iterator allocates an RGBA canvas itself.
                    let (width, height) = decoder.dimensions();
                    limits
                        .clone()
                        .reserve_buffer(width, height, image::ColorType::Rgba8)?;
                    validate_frames(decoder.into_frames(), limits)?;
                } else {
                    limits.reserve(decoder.total_bytes())?;
                    DynamicImage::from_decoder(decoder)?;
                }
            }
            _ => {
                let mut reader = ImageReader::with_format(input, format);
                reader.limits(limits);
                reader.decode()?;
            }
        }
    }
    Ok(format.extensions_str()[0])
}

#[derive(Debug, thiserror::Error)]
#[error("{0} is not an image: {1}")]
struct InvalidPage(Url, anyhow::Error);

/// A page's name in the archive. Browsers cache pages by name, so it identifies
/// the image: downloading a chapter again reuses the pages that are the same
/// and shows the ones that changed. Fails if the data isn't an image.
fn page_name(rank: i64, url: &Url, data: &[u8]) -> Result<String> {
    let extension = image_extension(data).map_err(|e| InvalidPage(url.clone(), e))?;
    let hash = Sha256::digest(data);
    let hash = u64::from_be_bytes(hash[..8].try_into().expect("a SHA-256 hash has 32 bytes"));
    Ok(format!("{}{hash:016x}.{extension}", page_prefix(rank)))
}

#[derive(Debug)]
pub enum Command {
    InsertIntoQueue(i64),
    InsertIntoQueueBySourcePath(i64, String),
    CleanupCancelledChapter(DownloadQueueEntry),
    Download,
}

/// Downloads are paused while this file exists.
pub fn pause_file(download_dir: impl AsRef<Path>) -> PathBuf {
    download_dir.as_ref().join(".pause")
}

pub struct DownloadWorker<C, D, M, L>
where
    C: ChapterRepository + 'static,
    D: DownloadRepository + 'static,
    M: MangaRepository + 'static,
    L: LibraryRepository + 'static,
{
    download_dir: PathBuf,
    chapter_repo: C,
    manga_repo: M,
    download_repo: D,
    library_repo: L,
    ext: ExtensionManager,
    _notifier: Notification<UserRepositoryImpl>,
    rx: DownloadReceiver,
    pending_commands: VecDeque<Command>,
    chapter_update_receiver: ChapterUpdateReceiver,
    auto_download_chapter: bool,
    validated_chapter: Option<i64>,
}

impl<C, D, M, L> DownloadWorker<C, D, M, L>
where
    C: ChapterRepository + 'static,
    D: DownloadRepository + 'static,
    M: MangaRepository + 'static,
    L: LibraryRepository + 'static,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new<P: AsRef<Path>>(
        dir: P,
        chapter_repo: C,
        manga_repo: M,
        download_repo: D,
        library_repo: L,
        ext: ExtensionManager,
        notifier: Notification<UserRepositoryImpl>,
        download_receiver: DownloadReceiver,
        chapter_update_receiver: ChapterUpdateReceiver,
        auto_download_chapter: bool,
    ) -> Self {
        Self {
            download_dir: PathBuf::new().join(dir),
            chapter_repo,
            manga_repo,
            download_repo,
            library_repo,
            ext: ext.with_priority(RequestPriority::Low),
            _notifier: notifier,
            rx: download_receiver,
            pending_commands: VecDeque::new(),
            chapter_update_receiver,
            auto_download_chapter,
            validated_chapter: None,
        }
    }

    async fn insert_to_queue(&mut self, chapter: &Chapter) -> Result<(), anyhow::Error> {
        // source ids 10000 and greater are reserved for the local source
        if chapter.source_id >= 10000 {
            anyhow::bail!("local source can't be downloaded");
        }

        if chapter.removed_at.is_some() {
            anyhow::bail!(
                "chapter {} is no longer available from its source",
                chapter.id
            );
        }

        // Get the new pages before touching an earlier attempt. A finished
        // download stays readable until `finish_chapter` replaces it.
        let manga = self.manga_repo.get_manga_by_id(chapter.manga_id).await?;
        let pages = self
            .ext
            .get_pages(manga.source_id, chapter.path.clone())
            .await?;
        if pages.is_empty() {
            anyhow::bail!("source returned no pages for chapter {}", chapter.id);
        }

        let source = self.ext.get_source_info(manga.source_id)?;
        let source_name = sanitize_filename(&source.name);
        let manga_title = sanitize_filename(&manga.title);
        let chapter_title = sanitize_filename(&format!("{} - {}", chapter.number, chapter.title));

        let manga_path = self.download_dir.join(&source_name).join(&manga_title);

        self.save_manga_info_if_not_exists(&manga_path, &manga)
            .await?;

        if self.validated_chapter == Some(chapter.id) {
            self.validated_chapter = None;
        }

        // Remove any leftover temp file from a previous interrupted download
        let temp_archive = manga_path.join(archive_name(&chapter_title, chapter.id, true));
        if async_fs::try_exists(&temp_archive).await? {
            debug!("removing leftover temp archive {}", temp_archive.display());
            async_fs::remove_file(temp_archive).await?;
        }

        // Also clear any stale queue entries for this chapter
        self.download_repo
            .delete_single_chapter_download_queue(chapter.id)
            .await?;

        let priority = self
            .download_repo
            .get_download_queue_last_priority()
            .await?
            .map_or(0, |p| p + 1);

        let mut queue = vec![];
        let date_added = Utc::now().naive_utc();
        for (rank, page) in pages.iter().enumerate() {
            queue.push(DownloadQueue {
                id: 0,
                source_id: source.id,
                source_name: source_name.clone(),
                manga_id: manga.id,
                manga_title: manga_title.clone(),
                chapter_id: chapter.id,
                chapter_title: chapter_title.clone(),
                rank: rank as _,
                url: page.clone(),
                priority,
                date_added,
            });
        }

        self.download_repo.insert_download_queue(&queue).await?;

        Ok(())
    }

    async fn paused(&self) -> bool {
        async_fs::try_exists(pause_file(&self.download_dir))
            .await
            .unwrap_or(false)
    }

    async fn cleanup_cancelled_chapter(&mut self, chapter: &DownloadQueueEntry) -> Result<()> {
        // A requeue may have arrived before this cleanup command. Its archive
        // belongs to the new download and must be preserved.
        if !self
            .download_repo
            .get_download_queue(&[chapter.chapter_id])
            .await?
            .is_empty()
        {
            return Ok(());
        }
        if self.validated_chapter == Some(chapter.chapter_id) {
            self.validated_chapter = None;
        }
        let tmp = self
            .download_dir
            .join(&chapter.source_name)
            .join(&chapter.manga_title)
            .join(archive_name(
                &chapter.chapter_title,
                chapter.chapter_id,
                true,
            ));
        match async_fs::remove_file(tmp).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn open_archive(path: &Path, validate: bool) -> Result<Option<ZipArchive<File>>> {
        let path = path.to_owned();
        spawn_blocking(move || {
            match File::open(path) {
                Ok(file) => {
                    let mut archive = ZipArchive::new(file)?;
                    if validate {
                        // Reading through EOF checks both decompression and CRC; a
                        // readable directory alone does not guarantee intact pages.
                        for index in 0..archive.len() {
                            let page = archive.by_index(index)?;
                            let name = page.name()?.into_owned();
                            let mut data = Vec::new();
                            if let Err(error) =
                                page.take(MAX_PAGE_BYTES as u64 + 1).read_to_end(&mut data)
                            {
                                if matches!(
                                    error.kind(),
                                    ErrorKind::InvalidData
                                        | ErrorKind::InvalidInput
                                        | ErrorKind::UnexpectedEof
                                ) {
                                    return Err(ZipError::InvalidArchive(
                                        format!("damaged page {name}: {error}").into(),
                                    )
                                    .into());
                                }
                                return Err(error.into());
                            }
                            if let Err(error) = image_extension(&data) {
                                return Err(ZipError::InvalidArchive(
                                    format!("invalid image {name}: {error}").into(),
                                )
                                .into());
                            }
                        }
                    }
                    Ok(Some(archive))
                }
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        })
        .await?
    }

    async fn restart_chapter(&self, queue: &DownloadQueue, tmp: &Path) -> Result<()> {
        warn!(
            "restarting interrupted download for chapter {} of {}",
            queue.chapter_title, queue.manga_title
        );
        // Reset the database first so another interruption cannot leave completed
        // pages pointing at an archive that has already been removed.
        self.download_repo
            .reset_chapter_download_progress(queue.chapter_id)
            .await?;
        match async_fs::remove_file(tmp).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn finish_chapter(
        &self,
        queue: &DownloadQueue,
        tmp: &Path,
        archive_path: &Path,
    ) -> Result<()> {
        if async_fs::try_exists(tmp).await? {
            async_fs::rename(tmp, archive_path).await?;
        }
        let previous = self
            .download_repo
            .get_chapter_downloaded_path(queue.chapter_id)
            .await?;
        self.download_repo
            .update_chapter_downloaded_path(
                queue.chapter_id,
                Some(archive_path.display().to_string()),
            )
            .await?;
        // An earlier download may have a different name. Compare the files, as
        // the download directory may have been reached by another path then.
        // Failing to delete it only leaves a file behind, so the new one still
        // counts as finished.
        if let Some(previous) = previous
            && let Ok(previous_file) = async_fs::canonicalize(&previous).await
            && previous_file != async_fs::canonicalize(archive_path).await?
            && !self
                .download_repo
                .is_archive_shared(queue.chapter_id, &previous)
                .await?
            && let Err(error) = async_fs::remove_file(&previous).await
            && error.kind() != ErrorKind::NotFound
        {
            warn!("failed to delete replaced download {previous}: {error}");
        }
        self.download_repo
            .delete_single_chapter_download_queue(queue.chapter_id)
            .await?;
        Ok(())
    }

    async fn save_manga_info_if_not_exists(
        &self,
        manga_path: &PathBuf,
        manga: &Manga,
    ) -> Result<()> {
        let manga_path = manga_path.clone();
        let manga = manga.clone();
        spawn_blocking(move || {
            let path = manga_path.join("details.json");
            if path.exists() {
                return Ok(());
            }

            debug!("creating directory: {}", path.display());
            fs::create_dir_all(manga_path)?;

            let manga_info = LocalMangaInfo {
                title: Some(manga.title),
                author: if manga.author.is_empty() {
                    None
                } else {
                    Some(manga.author)
                },
                genre: Some(manga.genre),
                status: manga.status,
                description: manga.description,
                cover_path: None,
            };

            let mut file = File::create(&path)?;
            serde_json::to_writer_pretty(&mut file, &manga_info)?;

            Ok(())
        })
        .await?
    }

    async fn write_page(
        manga_path: &Path,
        tmp: &Path,
        rank: i64,
        url: &Url,
        data: Bytes,
        append: bool,
    ) -> Result<()> {
        let manga_path = manga_path.to_owned();
        let tmp = tmp.to_owned();
        let url = url.clone();
        spawn_blocking(move || {
            #[cfg(test)]
            tests::before_archive_write(&tmp);
            let name = page_name(rank, &url, &data)?;
            fs::create_dir_all(manga_path)?;
            let mut zip = if append {
                ZipWriter::new_append(fs::OpenOptions::new().read(true).write(true).open(tmp)?)?
            } else {
                ZipWriter::new(File::create(tmp)?)
            };
            zip.start_file(
                name,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
            )?;
            zip.write_all(&data)?;
            zip.finish()?.sync_all()?;
            Ok(())
        })
        .await?
    }

    async fn fetch_image(&mut self, queue: &DownloadQueue, url: &Url) -> Result<Option<Bytes>> {
        let ext = self.ext.clone();
        let cancelled = {
            let request = async {
                let mut attempts = 0;
                loop {
                    match ext.get_image_bytes(queue.source_id, url.to_string()).await {
                        Ok(bytes) => return Ok(bytes),
                        Err(error) => {
                            error!(
                                "failed to download {} (attempt {}/{MAX_RETRIES}), reason: {error}",
                                queue.url,
                                attempts + 1
                            );
                        }
                    }
                    attempts += 1;
                    if attempts >= MAX_RETRIES {
                        return Err(anyhow!(
                            "failed to download {url} after {MAX_RETRIES} attempts"
                        ));
                    }
                    sleep(RETRY_DELAY).await;
                }
            };
            tokio::pin!(request);
            let mut commands_open = true;
            loop {
                tokio::select! {
                    biased;
                    command = self.rx.recv(), if commands_open => {
                        match command {
                            Some(Command::CleanupCancelledChapter(chapter)) => {
                                if chapter.chapter_id == queue.chapter_id {
                                    // A requeue makes the old cleanup stale. Check
                                    // before dropping the current image request.
                                    match self.download_repo.get_download_queue(&[chapter.chapter_id]).await {
                                        Ok(queued) if queued.is_empty() => break chapter,
                                        Ok(_) => continue,
                                        Err(error) => {
                                            error!("failed to check cancellation for chapter {}: {error}", chapter.chapter_id);
                                            continue;
                                        }
                                    }
                                }
                                // No archive write is running while fetching an
                                // image, so other chapters can be cleaned up too.
                                if let Err(error) = self.cleanup_cancelled_chapter(&chapter).await {
                                    error!("failed to clean up cancelled chapter {}: {error}", chapter.chapter_id);
                                }
                            }
                            Some(command) => self.pending_commands.push_back(command),
                            None => commands_open = false,
                        }
                    }
                    result = &mut request => return result.map(Some),
                }
            }
        };
        // Drop the request before cleanup. Pending admission is withdrawn;
        // an already dispatched call remains supervised by the VM and cannot
        // write an archive after this download returns.
        if let Err(error) = self.cleanup_cancelled_chapter(&cancelled).await {
            error!(
                "failed to clean up cancelled chapter {}: {error}",
                cancelled.chapter_id
            );
        }
        Ok(None)
    }

    // Returns whether there was work, including recovery or finalization.
    async fn download(&mut self) -> Result<bool> {
        // Reuse validation only across successful downloads. A failed write
        // may leave damaged entries, so every error forces a fresh check.
        let validated_chapter = self.validated_chapter.take();
        let Some(queue) = self.download_repo.get_single_download_queue().await? else {
            return Ok(false);
        };
        let progress = self
            .download_repo
            .get_download_queue(&[queue.chapter_id])
            .await?;
        let Some(progress) = progress.first() else {
            // The chapter may have been removed while we were reading it.
            return Ok(true);
        };
        let complete = progress.downloaded == progress.total;
        let manga_path = self
            .download_dir
            .join(&queue.source_name)
            .join(&queue.manga_title);
        let archive_path =
            manga_path.join(archive_name(&queue.chapter_title, queue.chapter_id, false));
        let tmp = manga_path.join(archive_name(&queue.chapter_title, queue.chapter_id, true));

        // A completed queue may have been interrupted before or after the rename.
        // Never use an older final archive to resume a partially downloaded chapter.
        let archive =
            match Self::open_archive(&tmp, validated_chapter != Some(queue.chapter_id)).await {
                Ok(None) if complete => Self::open_archive(&archive_path, true).await,
                result => result,
            };
        let archive = match archive {
            Ok(archive) => archive,
            Err(error)
                if matches!(
                    error.downcast_ref::<ZipError>(),
                    Some(ZipError::InvalidArchive(_))
                ) =>
            {
                self.restart_chapter(&queue, &tmp).await?;
                return Ok(true);
            }
            Err(error) => return Err(error),
        };
        let readable_pages: Vec<String> = archive
            .iter()
            .flat_map(|archive| archive.file_names())
            .filter_map(|name| name.ok())
            .filter(|name| local::is_image(Path::new(name.as_ref())))
            .map(Into::into)
            .collect();
        if readable_pages.len() < progress.downloaded as usize {
            drop(archive);
            self.restart_chapter(&queue, &tmp).await?;
            return Ok(true);
        }
        if complete {
            drop(archive);
            self.finish_chapter(&queue, &tmp, &archive_path).await?;
            return Ok(true);
        }

        let url = Url::parse(&queue.url)?;
        // If the app stopped after writing the page but before updating SQLite,
        // keep the existing entry instead of appending a duplicate.
        let prefix = page_prefix(queue.rank);
        let already_written = readable_pages.iter().any(|name| name.starts_with(&prefix));
        let append = archive.is_some();
        drop(archive);
        if !already_written {
            let Some(data) = self.fetch_image(&queue, &url).await? else {
                return Ok(true);
            };

            // Finish and flush in one blocking task, awaiting it before progress
            // updates or cleanup commands can run. A hard exit during this write
            // is handled by archive recovery on the next run.
            if let Err(error) =
                Self::write_page(&manga_path, &tmp, queue.rank, &url, data, append).await
            {
                if error.is::<InvalidPage>()
                    && self
                        .download_repo
                        .record_validation_failure(queue.id)
                        .await?
                {
                    error!(
                        "chapter {} failed image validation repeatedly: {error}",
                        queue.chapter_id
                    );
                    return Ok(true);
                }
                return Err(error);
            }
        }

        self.download_repo
            .mark_single_download_queue_as_completed(queue.id)
            .await?;
        if self
            .download_repo
            .get_single_chapter_download_status(queue.chapter_id)
            .await?
        {
            self.finish_chapter(&queue, &tmp, &archive_path).await?;
        } else {
            self.validated_chapter = Some(queue.chapter_id);
        }
        Ok(true)
    }

    pub async fn run(mut self) {
        let mut next_download = Some(Instant::now());
        loop {
            // Drain commands received during the fetch before starting more work.
            tokio::select! {
                _ = async {
                    match next_download {
                        Some(deadline) => sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                }, if self.pending_commands.is_empty() => {
                    next_download = if self.paused().await {
                        None
                    } else {
                        match self.download().await {
                            Ok(true) => Some(Instant::now()),
                            Ok(false) => None,
                            Err(error) => {
                                error!("download worker error: {error}; retrying in {} seconds", QUEUE_RETRY_DELAY.as_secs());
                                Some(Instant::now() + QUEUE_RETRY_DELAY)
                            }
                        }
                    };
                }
                Ok(chapter) = self.chapter_update_receiver.recv(), if self.pending_commands.is_empty() => {
                    if self.auto_download_chapter {
                        let manga = self.manga_repo.get_manga_by_id(chapter.chapter.manga_id).await;
                        let manga_title = manga.map(|m| m.title).unwrap_or_default();
                        // Check if chapter is already downloaded
                        match self.download_repo.get_chapter_downloaded_path(chapter.chapter.id).await {
                            Ok(Some(_)) => {
                                debug!("chapter {} for manga {} already downloaded, skipping", chapter.chapter.title, manga_title);
                                continue;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                error!("failed to get downloaded path for chapter {}, reason: {:?}", chapter.chapter.id, e);
                            }
                        }
                        match self.library_repo.get_users_by_manga_id(chapter.chapter.manga_id).await {
                            Ok(users) => {
                                if users.is_empty() {
                                    debug!("manga {} not in library, skipping auto download for chapter {}", manga_title, chapter.chapter.title);
                                    continue;
                                }
                            }
                            Err(e) => {
                                error!("failed to get library users for manga {}, reason: {:?}", manga_title, e);
                            }
                        }

                        let insert_result = self
                            .insert_to_queue(&chapter.chapter)
                            .await;
                        match insert_result {
                            Err(e) => {
                                error!("failed to insert queue, reason {e}");
                            } Ok(()) => {
                                next_download.get_or_insert_with(Instant::now);
                            }
                        }
                    }
                }
                Some(cmd) = async {
                    match self.pending_commands.pop_front() {
                        Some(command) => Some(command),
                        None => self.rx.recv().await,
                    }
                } => {
                    match cmd {
                        Command::InsertIntoQueue(chapter_id) => {
                            let chapter_result = self
                                .chapter_repo
                                .get_chapter_by_id(chapter_id)
                                .await;
                            match chapter_result {
                                Ok(chapter) => {
                                    let insert_result = self.insert_to_queue(&chapter).await;
                                    match insert_result {
                                        Err(e) => {
                                            error!("failed to insert queue, reason {e}");
                                        }
                                        Ok(()) => {
                                            next_download.get_or_insert_with(Instant::now);
                                        }
                                    }
                                }
                                Err(e) => {
                                    error!("chapter {chapter_id} not found, {e}");
                                }
                            }
                        }
                        Command::InsertIntoQueueBySourcePath(source_id, path) => {
                            let chapter_result = self
                                .chapter_repo
                                .get_chapter_by_source_id_path(source_id, &path)
                                .await;
                            match chapter_result {
                                Ok(chapter) => {
                                    let insert_result = self.insert_to_queue(&chapter).await;
                                    match insert_result {
                                        Err(e) => {
                                            error!("failed to insert queue, reason {e}");
                                        }
                                        Ok(()) => {
                                            next_download.get_or_insert_with(Instant::now);
                                        }
                                    }
                                }
                                Err(e) => {
                                    error!("chapter {source_id} {path} not found: {e}");
                                }
                            }
                        }
                        Command::CleanupCancelledChapter(chapter) => {
                            // Commands run between page downloads, so an image
                            // request cannot recreate the archive after cleanup.
                            if let Err(error) = self.cleanup_cancelled_chapter(&chapter).await {
                                error!("failed to clean up cancelled chapter {}: {error}", chapter.chapter_id);
                            }
                        }
                        Command::Download => {
                            next_download = Some(Instant::now());
                        }
                    }
                }
            }
        }
    }
}

pub fn channel() -> (DownloadSender, DownloadReceiver) {
    tokio::sync::mpsc::unbounded_channel::<Command>()
}

#[allow(clippy::too_many_arguments)]
pub fn start<C, D, M, L, P>(
    dir: P,
    chapter_repo: C,
    manga_repo: M,
    download_repo: D,
    library_repo: L,
    ext: ExtensionManager,
    notifier: Notification<UserRepositoryImpl>,
    download_receiver: DownloadReceiver,
    chapter_update_receiver: ChapterUpdateReceiver,
    auto_download_chapter: bool,
) -> JoinHandle<()>
where
    C: ChapterRepository + 'static,
    D: DownloadRepository + 'static,
    M: MangaRepository + 'static,
    L: LibraryRepository + 'static,
    P: AsRef<Path>,
{
    let download_worker = DownloadWorker::new(
        dir,
        chapter_repo,
        manga_repo,
        download_repo,
        library_repo,
        ext,
        notifier,
        download_receiver,
        chapter_update_receiver,
        auto_download_chapter,
    );

    tokio::spawn(download_worker.run())
}
