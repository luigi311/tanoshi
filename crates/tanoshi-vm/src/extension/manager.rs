use std::{
    future::Future,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Mutex as StdMutex, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use bytes::Bytes;
use fnv::FnvHashMap;
use tanoshi_lib::prelude::{ChapterInfo, Input, Lang, MangaInfo, SourceInfo, Version};
use tokio::{io::AsyncWriteExt, sync::Mutex as AsyncMutex};

use crate::{
    PLUGIN_EXTENSION,
    prelude::{Source, SourceEntry, SourceMetadata},
};

use super::queue::{RequestPermit, RequestPriority};
use super::source::{SourceAdmission, SourceHealth, panic_payload_message};
use super::worker::{
    WorkerCallError, WorkerClient, WorkerErrorKind, WorkerRequest, WorkerValue, resolve_worker_path,
};

const STAGED_LIBRARY_PREFIX: &str = ".tanoshi-staged-";
const INSTALL_TEMP_PREFIX: &str = ".tanoshi-install-";
// Left by earlier versions; they must not be loaded as plugins.
const INSTALL_BACKUP_PREFIX: &str = ".tanoshi-backup-";
const CALL_RUNNING: u8 = 0;
const CALL_ABANDONED: u8 = 1;
const CALL_COMPLETE: u8 = 2;
static UNIQUE_PATH_COUNTER: AtomicU64 = AtomicU64::new(0);
pub const DEFAULT_MAX_CONCURRENT_CALLS: usize = 8;
pub const DEFAULT_METADATA_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_IMAGE_TIMEOUT: Duration = Duration::from_secs(120);
const MIN_EXTENSION_TIMEOUT: Duration = Duration::from_millis(1);

struct AbandonedCallTracker {
    state: AtomicU8,
    health: Arc<SourceHealth>,
}

impl AbandonedCallTracker {
    fn new(health: Arc<SourceHealth>) -> Arc<Self> {
        Arc::new(Self {
            state: AtomicU8::new(CALL_RUNNING),
            health,
        })
    }

    fn mark_abandoned(&self) -> Option<usize> {
        self.state
            .compare_exchange(
                CALL_RUNNING,
                CALL_ABANDONED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| self.health.start_abandoned_call())
    }

    fn complete(&self) {
        if self
            .state
            .compare_exchange(
                CALL_RUNNING,
                CALL_COMPLETE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return;
        }

        if self
            .state
            .compare_exchange(
                CALL_ABANDONED,
                CALL_COMPLETE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.health.complete_abandoned_call();
        }
    }
}

fn is_managed_library_name(name: &str) -> bool {
    name.starts_with(STAGED_LIBRARY_PREFIX)
        || name.starts_with(INSTALL_TEMP_PREFIX)
        || name.starts_with(INSTALL_BACKUP_PREFIX)
}

fn normalize_plugin_name(name: &str) -> String {
    let name = Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(name);
    let extension = format!(".{PLUGIN_EXTENSION}");
    name.strip_suffix(&extension).unwrap_or(name).to_lowercase()
}

/// The file a source repository has for a source of this name.
pub fn plugin_file_name(source_name: &str) -> String {
    format!("{}.{PLUGIN_EXTENSION}", normalize_plugin_name(source_name))
}

fn entry_plugin_name(entry: &SourceEntry) -> String {
    entry
        .plugin_path()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(normalize_plugin_name)
        .unwrap_or_else(|| normalize_plugin_name(entry.source_name()))
}

fn unexpected_worker_value(expected: &str, value: WorkerValue) -> anyhow::Error {
    anyhow!("expected {expected} response, got {value:?}")
}

fn decode_unit(value: WorkerValue) -> Result<()> {
    match value {
        WorkerValue::Unit => Ok(()),
        value => Err(unexpected_worker_value("unit", value)),
    }
}

fn decode_inputs(value: WorkerValue) -> Result<Vec<Input>> {
    match value {
        WorkerValue::Inputs(value) => Ok(value),
        value => Err(unexpected_worker_value("inputs", value)),
    }
}

fn decode_manga_list(value: WorkerValue) -> Result<Vec<MangaInfo>> {
    match value {
        WorkerValue::MangaList(value) => Ok(value),
        value => Err(unexpected_worker_value("manga list", value)),
    }
}

fn decode_manga(value: WorkerValue) -> Result<MangaInfo> {
    match value {
        WorkerValue::Manga(value) => Ok(value),
        value => Err(unexpected_worker_value("manga", value)),
    }
}

fn decode_chapters(value: WorkerValue) -> Result<Vec<ChapterInfo>> {
    match value {
        WorkerValue::Chapters(value) => Ok(value),
        value => Err(unexpected_worker_value("chapters", value)),
    }
}

fn decode_pages(value: WorkerValue) -> Result<Vec<String>> {
    match value {
        WorkerValue::Pages(value) => Ok(value),
        value => Err(unexpected_worker_value("pages", value)),
    }
}

fn decode_image(value: WorkerValue) -> Result<Bytes> {
    match value {
        WorkerValue::Image { bytes } => Ok(Bytes::from(bytes)),
        value => Err(unexpected_worker_value("image", value)),
    }
}

fn cleanup_managed_libraries(dir: &Path) {
    let current_process_marker = format!("-{}-", std::process::id());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            warn!(
                "failed to scan {} for stale extension files: {error}",
                dir.display()
            );
            return;
        }
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !is_managed_library_name(name) {
            continue;
        }
        if name.contains(&current_process_marker) {
            continue;
        }

        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            warn!(
                "failed to remove stale extension file {}: {error}",
                path.display()
            );
        }
    }
}

/// A staged file, deleted unless it was moved into place.
struct TemporaryFile(PathBuf);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            warn!(
                "failed to remove temporary file {}: {error}",
                self.0.display()
            );
        }
    }
}

#[derive(Clone, Copy)]
struct ExtensionCall {
    operation: &'static str,
    timeout: Duration,
    quarantine_on_panic: bool,
}

#[derive(Debug)]
pub enum ExtensionError {
    MissingSource,
    Operational { kind: &'static str, message: String },
}

impl ExtensionError {
    fn operational(kind: &'static str, message: impl Into<String>) -> Self {
        Self::Operational {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ExtensionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingSource => formatter.write_str("no such source"),
            Self::Operational { kind, message } => write!(formatter, "[{kind}] {message}"),
        }
    }
}

impl std::error::Error for ExtensionError {}

fn missing_source_error() -> anyhow::Error {
    anyhow::Error::new(ExtensionError::MissingSource)
}

fn operational_extension_error(kind: &'static str, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(ExtensionError::operational(kind, message))
}

#[derive(Clone, Copy, Debug)]
pub struct ExtensionManagerOptions {
    /// Maximum simultaneous calls per source, shared by users and background
    /// jobs. Installed extensions execute these calls in one worker process,
    /// sharing their HTTP clients, rate limits, caches, and preferences.
    pub max_concurrent_calls: usize,
    /// Execution deadlines start after a request gets a slot in its source queue.
    pub metadata_timeout: Duration,
    pub image_timeout: Duration,
}

impl Default for ExtensionManagerOptions {
    fn default() -> Self {
        Self {
            max_concurrent_calls: DEFAULT_MAX_CONCURRENT_CALLS,
            metadata_timeout: DEFAULT_METADATA_TIMEOUT,
            image_timeout: DEFAULT_IMAGE_TIMEOUT,
        }
    }
}

#[derive(Clone)]
pub struct ExtensionManager {
    dir: PathBuf,
    extensions: Arc<RwLock<FnvHashMap<i64, Arc<SourceEntry>>>>,
    lifecycle_locks: Arc<StdMutex<FnvHashMap<String, Arc<AsyncMutex<()>>>>>,
    options: ExtensionManagerOptions,
    worker_path: PathBuf,
    priority: RequestPriority,
}

pub fn dummy_source_info(id: i64) -> SourceInfo {
    SourceInfo {
        id,
        name: format!("Missing source {id}"),
        url: String::new(),
        version: "",
        icon: "",
        languages: Lang::All,
        nsfw: false,
    }
}

impl ExtensionManager {
    pub fn new<P: AsRef<Path>>(extension_dir: P) -> Self {
        Self::new_with_options(extension_dir, ExtensionManagerOptions::default())
    }

    pub fn new_with_options<P: AsRef<Path>>(
        extension_dir: P,
        mut options: ExtensionManagerOptions,
    ) -> Self {
        let configured_max_concurrent_calls = options.max_concurrent_calls;
        options.max_concurrent_calls =
            configured_max_concurrent_calls.clamp(1, tokio::sync::Semaphore::MAX_PERMITS);
        if configured_max_concurrent_calls == 0 {
            warn!("configured extension concurrency is zero; using one call per source instead");
        } else if configured_max_concurrent_calls > tokio::sync::Semaphore::MAX_PERMITS {
            warn!(
                "configured extension concurrency {} exceeds Tokio's maximum {}; using {} instead",
                configured_max_concurrent_calls,
                tokio::sync::Semaphore::MAX_PERMITS,
                tokio::sync::Semaphore::MAX_PERMITS
            );
        }
        if options.metadata_timeout.is_zero() {
            warn!(
                "configured extension metadata timeout is zero; using {:?} instead",
                MIN_EXTENSION_TIMEOUT
            );
            options.metadata_timeout = MIN_EXTENSION_TIMEOUT;
        }
        if options.image_timeout.is_zero() {
            warn!(
                "configured extension image timeout is zero; using {:?} instead",
                MIN_EXTENSION_TIMEOUT
            );
            options.image_timeout = MIN_EXTENSION_TIMEOUT;
        }
        let dir = PathBuf::new().join(extension_dir);
        cleanup_managed_libraries(&dir);
        Self {
            dir,
            extensions: Arc::new(RwLock::new(FnvHashMap::default())),
            lifecycle_locks: Arc::new(StdMutex::new(FnvHashMap::default())),
            options,
            worker_path: resolve_worker_path(),
            priority: RequestPriority::High,
        }
    }

    /// Change the priority of calls made through this handle. Clones share the
    /// same per-source queues; waiting high-priority calls run before low ones.
    pub fn with_priority(mut self, priority: RequestPriority) -> Self {
        self.priority = priority;
        self
    }

    fn lifecycle_lock(&self, name: &str) -> Result<Arc<AsyncMutex<()>>> {
        let mut locks = self
            .lifecycle_locks
            .lock()
            .map_err(|error| anyhow!("failed to lock plugin lifecycle map: {error}"))?;
        Ok(locks
            .entry(normalize_plugin_name(name))
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone())
    }

    fn unique_managed_path(&self, source_path: &Path, prefix: &str) -> Result<PathBuf> {
        let file_name = source_path
            .file_name()
            .ok_or_else(|| anyhow!("extension path has no file name"))?
            .to_string_lossy();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let counter = UNIQUE_PATH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "{prefix}{}-{timestamp}-{counter}-{file_name}",
            std::process::id()
        );
        Ok(source_path.parent().unwrap_or(&self.dir).join(name))
    }

    fn stage_library(&self, plugin_path: &Path) -> Result<PathBuf> {
        let staged_path = self.unique_managed_path(plugin_path, STAGED_LIBRARY_PREFIX)?;
        if let Err(error) = std::fs::copy(plugin_path, &staged_path) {
            let _ = std::fs::remove_file(&staged_path);
            return Err(error.into());
        }
        Ok(staged_path)
    }

    fn read(&self) -> Result<RwLockReadGuard<'_, FnvHashMap<i64, Arc<SourceEntry>>>> {
        self.extensions
            .read()
            .map_err(|e| anyhow!("failed to lock read: {e}"))
    }

    fn write(&self) -> Result<RwLockWriteGuard<'_, FnvHashMap<i64, Arc<SourceEntry>>>> {
        self.extensions
            .write()
            .map_err(|e| anyhow!("failed to lock write: {e}"))
    }

    fn entry(&self, source_id: i64) -> Result<Arc<SourceEntry>> {
        self.read()?
            .get(&source_id)
            .cloned()
            .ok_or_else(missing_source_error)
    }

    async fn acquire_permit(
        &self,
        entry: &Arc<SourceEntry>,
        operation: &'static str,
    ) -> Result<RequestPermit> {
        let pending = entry.queue.acquire(self.priority);
        tokio::pin!(pending);
        loop {
            let changed = entry.health.admission_changed.notified();
            tokio::pin!(changed);
            // Register before checking health so quarantine or a circuit opening
            // cannot leave a request asleep behind permanently occupied slots.
            changed.as_mut().enable();
            self.ensure_source_available(entry, operation)?;
            tokio::select! {
                result = &mut pending => {
                    let permit = result.map_err(|_| operational_extension_error(
                        "extension-admission",
                        format!("source {} ({}) was stopped while waiting for {operation}",
                            entry.source_id, entry.source_name()),
                    ))?;
                    self.ensure_source_available(entry, operation)?;
                    return Ok(permit);
                }
                _ = &mut changed => {}
            }
        }
    }

    fn ensure_source_available(
        &self,
        entry: &Arc<SourceEntry>,
        operation: &'static str,
    ) -> Result<()> {
        let source_id = entry.source_id;
        let source_name = entry.source_name();
        match entry.health.admission() {
            SourceAdmission::Allowed => Ok(()),
            SourceAdmission::CircuitOpen { abandoned_calls } => {
                error!(
                    "EXTENSION CIRCUIT OPEN: source_id={source_id} source={source_name:?} operation={operation} has {abandoned_calls} timed-out native calls still running; rejecting new work"
                );
                Err(operational_extension_error(
                    "extension-circuit-open",
                    format!(
                        "source {source_id} ({source_name}) has {abandoned_calls} timed-out native calls still running; replace or restart the source before retrying {operation}"
                    ),
                ))
            }
            SourceAdmission::Quarantined => {
                error!(
                    "EXTENSION QUARANTINED: source_id={source_id} source={source_name:?} operation={operation}; rejecting new work until replacement or reload"
                );
                Err(operational_extension_error(
                    "extension-quarantined",
                    format!(
                        "source {source_id} ({source_name}) is quarantined; replace or reload the extension before retrying {operation}"
                    ),
                ))
            }
        }
    }

    async fn call_blocking<T, F>(
        &self,
        source_id: i64,
        call: ExtensionCall,
        request: WorkerRequest,
        decode: impl FnOnce(WorkerValue) -> Result<T> + Send + 'static,
        invoke: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&dyn tanoshi_lib::prelude::Extension) -> Result<T> + Send + 'static,
    {
        let entry = self.entry(source_id)?;
        self.call_blocking_entry(entry, call, request, decode, invoke)
            .await
    }

    async fn call_blocking_entry<T, F, D>(
        &self,
        entry: Arc<SourceEntry>,
        call: ExtensionCall,
        request: WorkerRequest,
        decode: D,
        invoke: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&dyn tanoshi_lib::prelude::Extension) -> Result<T> + Send + 'static,
        D: FnOnce(WorkerValue) -> Result<T> + Send + 'static,
    {
        self.call_blocking_with(entry, call, request, decode, move |entry| {
            entry.with_extension(invoke)
        })
        .await
    }

    async fn call_blocking_mut_entry<T, F, D>(
        &self,
        entry: Arc<SourceEntry>,
        call: ExtensionCall,
        request: WorkerRequest,
        decode: D,
        invoke: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut dyn tanoshi_lib::prelude::Extension) -> Result<T> + Send + 'static,
        D: FnOnce(WorkerValue) -> Result<T> + Send + 'static,
    {
        self.call_blocking_with(entry, call, request, decode, move |entry| {
            entry.with_extension_mut(invoke)
        })
        .await
    }

    async fn call_blocking_with<T, F, D>(
        &self,
        entry: Arc<SourceEntry>,
        call: ExtensionCall,
        request: WorkerRequest,
        decode: D,
        invoke: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&SourceEntry) -> Result<T> + Send + 'static,
        D: FnOnce(WorkerValue) -> Result<T> + Send + 'static,
    {
        let permit = self.acquire_permit(&entry, call.operation).await?;
        if let Some(worker) = entry.worker() {
            return self
                .call_worker(entry, call, worker, permit, request, decode)
                .await;
        }

        drop(request);
        drop(decode);
        Self::await_call_supervisor(
            entry.source_id,
            entry.source_name().to_owned(),
            call.operation,
            Self::call_native_inner(entry, call, permit, invoke),
        )
        .await
    }

    async fn call_native_inner<T, F>(
        entry: Arc<SourceEntry>,
        call: ExtensionCall,
        permit: RequestPermit,
        invoke: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&SourceEntry) -> Result<T> + Send + 'static,
    {
        let ExtensionCall {
            operation,
            timeout,
            quarantine_on_panic,
        } = call;
        let source_id = entry.source_id;
        let source_name = entry.source_name().to_owned();
        let health = entry.health.clone();
        let task_health = health.clone();
        let task_source_name = source_name.clone();
        let tracker = AbandonedCallTracker::new(health.clone());
        let task_tracker = tracker.clone();
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = match std::panic::catch_unwind(AssertUnwindSafe(|| invoke(&entry))) {
                Ok(result) => result,
                Err(payload) => {
                    let message = panic_payload_message(&*payload);
                    let quarantined = if quarantine_on_panic {
                        task_health.quarantine();
                        true
                    } else {
                        task_health.record_read_panic()
                    };
                    error!(
                        "EXTENSION PANIC: source_id={source_id} source={task_source_name:?} operation={operation} payload={message:?}"
                    );
                    if quarantined {
                        error!(
                            "EXTENSION QUARANTINED: source_id={source_id} source={task_source_name:?} operation={operation}; replace or reload the extension before retrying"
                        );
                    }
                    Err(operational_extension_error(
                        "extension-panicked",
                        format!(
                            "source {source_id} ({task_source_name}) {operation} panicked: {message}"
                        ),
                    ))
                }
            };
            task_tracker.complete();
            result
        });
        match tokio::time::timeout(timeout, task).await {
            Ok(Ok(Ok(value))) => {
                health.record_success();
                Ok(value)
            }
            Ok(Ok(Err(error))) => Err(error),
            Ok(Err(join_error)) => {
                if join_error.is_panic() {
                    let quarantined = if quarantine_on_panic {
                        health.quarantine();
                        true
                    } else {
                        health.record_read_panic()
                    };
                    error!(
                        "EXTENSION PANIC: source_id={source_id} source={source_name:?} operation={operation} blocking task panicked outside the extension boundary"
                    );
                    if quarantined {
                        error!(
                            "EXTENSION QUARANTINED: source_id={source_id} source={source_name:?} operation={operation}; replace or reload the extension before retrying"
                        );
                    }
                    return Err(operational_extension_error(
                        "extension-panicked",
                        format!("source {source_id} ({source_name}) {operation} panicked"),
                    ));
                }
                bail!(
                    "[extension-cancelled] source {source_id} ({source_name}) {operation} task was cancelled"
                );
            }
            Err(_) => {
                health.record_timeout();
                let abandoned_calls = tracker.mark_abandoned();
                if let Some(abandoned_calls) = abandoned_calls {
                    error!(
                        "EXTENSION ABANDONED CALL: source_id={source_id} source={source_name:?} operation={operation} remains active after timeout; abandoned_calls={abandoned_calls}"
                    );
                    if matches!(health.admission(), SourceAdmission::CircuitOpen { .. }) {
                        error!(
                            "EXTENSION CIRCUIT OPEN: source_id={source_id} source={source_name:?} operation={operation}; {abandoned_calls} timed-out native calls remain active and future calls are rejected"
                        );
                    }
                }
                error!(
                    "EXTENSION TIMEOUT: source_id={source_id} source={source_name:?} operation={operation} exceeded {timeout:?}; native call may still be running and its permit remains held"
                );
                Err(operational_extension_error(
                    "extension-timeout",
                    format!(
                        "source {source_id} ({source_name}) {operation} exceeded {timeout:?}; native call may still be running"
                    ),
                ))
            }
        }
    }

    async fn call_worker<T, D>(
        &self,
        entry: Arc<SourceEntry>,
        call: ExtensionCall,
        worker: Arc<WorkerClient>,
        permit: RequestPermit,
        request: WorkerRequest,
        decode: D,
    ) -> Result<T>
    where
        T: Send + 'static,
        D: FnOnce(WorkerValue) -> Result<T> + Send + 'static,
    {
        let join_source_id = entry.source_id;
        let join_source_name = entry.source_name().to_owned();
        let join_operation = call.operation;
        // The supervisor task, rather than the caller future, owns the permit
        // and response subscription. If an HTTP request or other caller is
        // cancelled, the supervisor still waits for its matching response or
        // deadline before releasing the permit.
        Self::await_call_supervisor(
            join_source_id,
            join_source_name,
            join_operation,
            Self::call_worker_inner(entry, call, worker, permit, request, decode),
        )
        .await
    }

    async fn await_call_supervisor<T, F>(
        source_id: i64,
        source_name: String,
        operation: &'static str,
        future: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let task = tokio::spawn(future);
        match task.await {
            Ok(result) => result,
            Err(error) if error.is_panic() => {
                error!(
                    "EXTENSION CALL SUPERVISOR PANIC: source_id={source_id} source={source_name:?} operation={operation}"
                );
                Err(operational_extension_error(
                    "extension-supervisor",
                    format!("source {source_id} ({source_name}) {operation} supervisor panicked"),
                ))
            }
            Err(error) => Err(operational_extension_error(
                "extension-supervisor",
                format!(
                    "source {source_id} ({source_name}) {operation} supervisor was cancelled: {error}"
                ),
            )),
        }
    }

    async fn call_worker_inner<T, D>(
        entry: Arc<SourceEntry>,
        call: ExtensionCall,
        worker: Arc<WorkerClient>,
        permit: RequestPermit,
        request: WorkerRequest,
        decode: D,
    ) -> Result<T>
    where
        T: Send + 'static,
        D: FnOnce(WorkerValue) -> Result<T> + Send + 'static,
    {
        let ExtensionCall {
            operation,
            timeout,
            quarantine_on_panic,
        } = call;
        let source_id = entry.source_id;
        let source_name = entry.source_name().to_owned();
        let health = entry.health.clone();
        let result = worker.request(request, timeout).await;
        drop(permit);

        match result {
            Ok(value) => {
                let value = decode(value).map_err(|error| {
                    error!(
                        "EXTENSION WORKER PROTOCOL ERROR: source_id={source_id} source={source_name:?} operation={operation} response={error}"
                    );
                    operational_extension_error(
                        "extension-worker-protocol",
                        format!(
                            "source {source_id} ({source_name}) {operation} returned an invalid response: {error}"
                        ),
                    )
                })?;
                health.record_success();
                Ok(value)
            }
            Err(WorkerCallError::Remote {
                kind: WorkerErrorKind::Operation,
                message,
            }) => Err(anyhow!(
                "[extension-error] source {source_id} ({source_name}) {operation} failed: {message}"
            )),
            // The request never reached the worker, so it says nothing about
            // the source's health.
            Err(WorkerCallError::QueueTimeout) => {
                warn!(
                    "EXTENSION WORKER BUSY: source_id={source_id} source={source_name:?} operation={operation} spent {timeout:?} waiting for dispatch or worker replacement; running calls were not disturbed"
                );
                Err(operational_extension_error(
                    "extension-worker-busy",
                    format!(
                        "source {source_id} ({source_name}) is busy; {operation} timed out after {timeout:?} waiting for dispatch or worker replacement"
                    ),
                ))
            }
            // The source was unloaded or replaced mid-call; the retired
            // entry's health no longer matters.
            Err(WorkerCallError::Stopped) => {
                warn!(
                    "EXTENSION WORKER STOPPED: source_id={source_id} source={source_name:?} operation={operation} was interrupted because the source was unloaded or replaced"
                );
                Err(anyhow!(
                    "[extension-stopped] source {source_id} ({source_name}) {operation} was interrupted because the source was unloaded or replaced"
                ))
            }
            Err(WorkerCallError::Admission(admission)) => {
                let (kind, message) = match admission {
                    SourceAdmission::Quarantined => (
                        "extension-quarantined",
                        "is quarantined; replace or reload the extension before retrying"
                            .to_owned(),
                    ),
                    SourceAdmission::CircuitOpen { abandoned_calls } => (
                        "extension-circuit-open",
                        format!("has {abandoned_calls} timed-out native calls still running"),
                    ),
                    SourceAdmission::Allowed => {
                        unreachable!("only rejected admissions return an error")
                    }
                };
                Err(operational_extension_error(
                    kind,
                    format!("source {source_id} ({source_name}) {message}"),
                ))
            }
            Err(WorkerCallError::Restarted { reason, message }) => {
                warn!(
                    "EXTENSION WORKER RESTARTED: source_id={source_id} source={source_name:?} operation={operation} reason={reason:?} {message}"
                );
                Err(operational_extension_error(
                    "extension-worker-restarted",
                    format!(
                        "source {source_id} ({source_name}) {operation} was interrupted by a worker restart ({reason:?}): {message}"
                    ),
                ))
            }
            Err(error) => {
                let quarantined = Self::record_worker_failure(&health, &error, quarantine_on_panic);
                let (kind, message) = match error {
                    WorkerCallError::Timeout => (
                        "TIMEOUT",
                        format!(
                            "exceeded {timeout:?}; the worker is restarting after a short drain of its other running calls"
                        ),
                    ),
                    WorkerCallError::Crashed(message) => ("CRASH", message),
                    WorkerCallError::Remote { kind, message } => {
                        ("PANIC", format!("{kind:?}: {message}"))
                    }
                    WorkerCallError::QueueTimeout
                    | WorkerCallError::Stopped
                    | WorkerCallError::Admission(_)
                    | WorkerCallError::Restarted { .. } => {
                        unreachable!("handled above")
                    }
                };
                error!(
                    "EXTENSION WORKER {kind}: source_id={source_id} source={source_name:?} operation={operation} {message}"
                );
                if quarantined {
                    error!(
                        "EXTENSION QUARANTINED: source_id={source_id} source={source_name:?} operation={operation}; replace or reload the extension before retrying"
                    );
                }
                let error_kind = if kind == "TIMEOUT" {
                    "extension-worker-timeout"
                } else if kind == "PANIC" {
                    "extension-panicked"
                } else {
                    "extension-worker-crashed"
                };
                Err(operational_extension_error(
                    error_kind,
                    format!("source {source_id} ({source_name}) {operation} failed: {message}"),
                ))
            }
        }
    }

    fn record_worker_failure(
        health: &SourceHealth,
        error: &WorkerCallError,
        quarantine_on_panic: bool,
    ) -> bool {
        match error {
            WorkerCallError::Timeout => {
                health.record_timeout();
                false
            }
            WorkerCallError::Crashed(_)
            | WorkerCallError::Remote {
                kind: WorkerErrorKind::Panic | WorkerErrorKind::Protocol,
                ..
            } => {
                if quarantine_on_panic {
                    health.quarantine();
                    true
                } else {
                    health.record_failure()
                }
            }
            _ => false,
        }
    }

    pub async fn load_all(&self) -> Result<()> {
        let mut read_dir = tokio::fs::read_dir(&self.dir).await?;
        while let Some(entry) = read_dir.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(PLUGIN_EXTENSION)
                && !is_managed_library_name(&name)
                && let Err(e) = self.load(&name).await
            {
                error!("failed to load {name}: {e}");
            }
        }
        Ok(())
    }

    pub async fn exists(&self, source_id: i64) -> Result<bool> {
        Ok(self.read()?.get(&source_id).is_some())
    }

    pub async fn list(&self) -> Result<Vec<SourceMetadata>> {
        let entries = self.read()?.values().cloned().collect::<Vec<_>>();
        Ok(entries
            .into_iter()
            .map(|entry| entry.source_info.clone())
            .collect())
    }

    /// Install a source that isn't installed yet.
    pub async fn install(&self, repo_url: &str, name: &str, source_id: i64) -> Result<()> {
        self.install_plugin(repo_url, name, source_id, None).await
    }

    /// Replace an installed source with a newer version. The installed one
    /// answers calls until then, and is kept if the new one can't be used.
    pub async fn update(&self, repo_url: &str, name: &str, source_id: i64) -> Result<()> {
        let installed = self.entry(source_id)?;
        self.install_plugin(repo_url, name, source_id, Some(installed))
            .await
    }

    async fn install_plugin(
        &self,
        repo_url: &str,
        name: &str,
        source_id: i64,
        installed: Option<Arc<SourceEntry>>,
    ) -> Result<()> {
        let source_file_url = format!("{repo_url}/{}/{}", env!("TARGET"), plugin_file_name(name));
        // An update keeps the installed file's name even if the source was
        // renamed, so the old version can't be loaded next to the new one.
        let plugin_name = installed
            .as_deref()
            .map_or_else(|| normalize_plugin_name(name), entry_plugin_name);
        let plugin_path = self.dir.join(&plugin_name).with_extension(PLUGIN_EXTENSION);

        info!("downloading {source_file_url}");

        let contents = reqwest::get(&source_file_url)
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        let temporary = TemporaryFile(self.unique_managed_path(&plugin_path, INSTALL_TEMP_PREFIX)?);
        let mut file = tokio::fs::File::create(&temporary.0).await?;
        file.write_all(&contents).await?;
        // The content must be on disk before the file replaces a working one.
        file.sync_all().await?;
        drop(file);

        let lifecycle_lock = self.lifecycle_lock(&plugin_name)?;
        let _lifecycle_guard = lifecycle_lock.lock_owned().await;

        let entry = self
            .load_worker_from_path(&temporary.0, plugin_path.clone())
            .await?;
        let replaced = match self
            .check_and_register(&entry, source_id, installed.as_ref(), &temporary.0)
            .await
        {
            Ok(replaced) => replaced,
            Err(error) => {
                if let Some(worker) = entry.worker() {
                    worker.shutdown().await;
                }
                return Err(error);
            }
        };
        if let Some(worker) = replaced.as_ref().and_then(|entry| entry.worker()) {
            worker.shutdown().await;
        }

        info!("installed extension {name}");

        Ok(())
    }

    /// Check that nothing else changed the source, or took its file, while the
    /// new plugin was prepared.
    fn ensure_unchanged(
        sources: &FnvHashMap<i64, Arc<SourceEntry>>,
        source_id: i64,
        installed: Option<&Arc<SourceEntry>>,
        plugin_path: &Path,
    ) -> Result<()> {
        match (installed, sources.get(&source_id)) {
            (None, None) => {}
            (Some(installed), Some(current)) if Arc::ptr_eq(installed, current) => {}
            (None, Some(_)) => bail!("source {source_id} is already installed"),
            (Some(_), _) => bail!("source {source_id} was changed by another request"),
        }
        if let Some(other) = sources
            .values()
            .find(|entry| entry.source_id != source_id && entry.plugin_path() == Some(plugin_path))
        {
            bail!(
                "{} is already used by {} ({})",
                plugin_path.display(),
                other.source_name(),
                other.source_id
            );
        }
        Ok(())
    }

    /// Replace the installed version with a loaded plugin, if it is the expected
    /// one and accepts the saved preferences.
    async fn check_and_register(
        &self,
        entry: &Arc<SourceEntry>,
        source_id: i64,
        installed: Option<&Arc<SourceEntry>>,
        temporary_path: &Path,
    ) -> Result<Option<Arc<SourceEntry>>> {
        ensure!(
            entry.source_id == source_id,
            "expected source {source_id}, but the downloaded extension is {} ({})",
            entry.source_name(),
            entry.source_id
        );
        if let Some(installed) = installed {
            let (new, old) = (&entry.source_info.version, &installed.source_info.version);
            ensure!(
                Version::from_str(new)? > Version::from_str(old)?,
                "the downloaded version {new} is not newer than the installed version {old}"
            );
        }
        if let Some(preferences) = self
            .read_preferences(source_id, installed.map(Arc::as_ref))
            .await?
        {
            self.apply_preferences(entry, preferences).await?;
        }

        let plugin_path = entry
            .plugin_path()
            .ok_or_else(|| anyhow!("extension has no file"))?;
        let mut sources = self.write()?;
        Self::ensure_unchanged(&sources, source_id, installed, plugin_path)?;
        // This either replaces the file or leaves it alone, and nothing after it
        // can fail. The running workers use their own copies of the plugins.
        std::fs::rename(temporary_path, plugin_path)?;
        let replaced = sources.insert(source_id, entry.clone());
        drop(sources);
        if let Some(replaced) = &replaced {
            replaced.queue.close();
        }
        Ok(replaced)
    }

    async fn load_worker_from_path(
        &self,
        source_path: &Path,
        plugin_path: PathBuf,
    ) -> Result<Arc<SourceEntry>> {
        let staged_path = self.stage_library(source_path)?;
        info!(
            "load {:?} from {:?}",
            staged_path.display(),
            plugin_path.display()
        );

        #[cfg(target_os = "macos")]
        if let Err(error) = std::process::Command::new("install_name_tool")
            .current_dir(staged_path.parent().unwrap())
            .arg("-id")
            .arg("''")
            .arg(staged_path.file_name().unwrap())
            .output()
        {
            error!("failed to run install_name_tool: {error}");
        }

        let worker = WorkerClient::new(
            staged_path.clone(),
            self.worker_path.clone(),
            self.options.metadata_timeout,
            self.options.max_concurrent_calls,
            Some(staged_path.clone()),
        );
        let (source_info, rustc_version, lib_version) = match worker.start().await {
            Ok(metadata) => metadata,
            Err(error) => {
                worker.shutdown().await;
                return Err(anyhow!(
                    "failed to start extension worker for {}: {error}",
                    plugin_path.display()
                ));
            }
        };

        Ok(Arc::new(SourceEntry::from_worker(
            source_info,
            worker,
            self.options.max_concurrent_calls,
            plugin_path,
            rustc_version,
            lib_version,
        )))
    }

    fn preferences_path(&self, source_id: i64) -> PathBuf {
        self.dir
            .join("preferences")
            .join(format!("{source_id}.json"))
    }

    fn display_preferences(&self, entry: &SourceEntry) -> PathBuf {
        self.dir
            .join(normalize_plugin_name(entry.source_name()))
            .with_extension("json")
    }

    // A plugin's filename can outlive its display name. Resolve the current
    // identity even if startup has not registered this file yet.
    async fn preference_identity(&self, plugin: &Path) -> Result<Option<(i64, PathBuf)>> {
        let identity = |entry: &SourceEntry| (entry.source_id, self.display_preferences(entry));
        if let Some(entry) = self
            .read()?
            .values()
            .find(|entry| entry.plugin_path() == Some(plugin))
        {
            return Ok(Some(identity(entry)));
        }
        let entry = match self.load_worker_from_path(plugin, plugin.to_owned()).await {
            Ok(entry) => entry,
            Err(error) => {
                warn!(
                    "cannot identify {} for preference migration: {error:#}",
                    plugin.display()
                );
                return Ok(None);
            }
        };
        if let Some(worker) = entry.worker() {
            worker.shutdown().await;
        }
        Ok(Some(identity(&entry)))
    }

    async fn read_preferences(
        &self,
        source_id: i64,
        installed: Option<&SourceEntry>,
    ) -> Result<Option<Vec<Input>>> {
        let path = self.preferences_path(source_id);
        let mut saved_path = path.clone();
        let mut ownership_known = true;
        if let Some(installed) = installed
            && !tokio::fs::try_exists(&path).await?
        {
            // Older versions saved edits under the display name even when
            // an update kept the original library filename. Only trust names
            // from the installed source, never from a downloaded candidate.
            let original = self
                .dir
                .join(entry_plugin_name(installed))
                .with_extension("json");
            let display = self.display_preferences(installed);
            let has_display = tokio::fs::try_exists(&display).await?;
            let mut display_claimed = false;
            let mut original_claimed = false;
            // Another plugin can use either name even when its library has
            // a different filename. Probe each installed identity only once.
            if has_display || (display != original && tokio::fs::try_exists(&original).await?) {
                let mut files = tokio::fs::read_dir(&self.dir).await?;
                while let Some(file) = files.next_entry().await? {
                    let candidate = file.path();
                    if candidate
                        .extension()
                        .is_none_or(|ext| ext != PLUGIN_EXTENSION)
                        || is_managed_library_name(&file.file_name().to_string_lossy())
                        || Some(candidate.as_path()) == installed.plugin_path()
                    {
                        continue;
                    }
                    let Some((id, settings)) = self.preference_identity(&candidate).await? else {
                        ownership_known = false;
                        continue;
                    };
                    if id != source_id {
                        display_claimed |= settings == display;
                        original_claimed |= settings == original;
                    }
                }
            }
            if has_display && ownership_known && !display_claimed {
                saved_path = display;
            } else if original_claimed {
                return Ok(None);
            } else {
                // An unknown identity still allows recovery by the installed
                // filename, but the file must stay in place.
                saved_path = original;
            }
        }
        let saved = match tokio::fs::read(&saved_path).await {
            Ok(saved) => saved,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(e).with_context(|| format!("cannot read {}", saved_path.display()));
            }
        };
        let preferences = serde_json::from_slice(&saved)
            .with_context(|| format!("invalid preferences in {}", saved_path.display()))?;
        if saved_path != path && ownership_known {
            let migrate = async {
                tokio::fs::create_dir_all(self.dir.join("preferences")).await?;
                tokio::fs::rename(&saved_path, &path).await
            };
            if let Err(error) = migrate.await {
                warn!("cannot migrate {}: {error}", saved_path.display());
            }
        }
        Ok(Some(preferences))
    }

    async fn apply_preferences(
        &self,
        entry: &Arc<SourceEntry>,
        preferences: Vec<Input>,
    ) -> Result<()> {
        self.call_blocking_mut_entry(
            entry.clone(),
            ExtensionCall {
                operation: "set_preferences",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: true,
            },
            WorkerRequest::SetPreferences {
                preferences: preferences.clone(),
            },
            decode_unit,
            move |extension| extension.set_preferences(preferences),
        )
        .await
    }

    pub async fn load(&self, name: &str) -> Result<()> {
        let plugin_name = normalize_plugin_name(name);
        let lifecycle_lock = self.lifecycle_lock(&plugin_name)?;
        let _lifecycle_guard = lifecycle_lock.lock_owned().await;
        let plugin_path = self.dir.join(&plugin_name).with_extension(PLUGIN_EXTENSION);
        let entry = self
            .load_worker_from_path(&plugin_path, plugin_path.clone())
            .await?;

        match self.read_preferences(entry.source_id, Some(&entry)).await {
            Ok(Some(preferences)) => {
                if let Err(error) = self.apply_preferences(&entry, preferences).await {
                    if let Some(worker) = entry.worker() {
                        worker.shutdown().await;
                    }
                    return Err(error);
                }
            }
            Ok(None) => {}
            // Keep the installed source available so its settings can be repaired.
            Err(error) => warn!("loading {plugin_name} with default preferences: {error:#}"),
        }
        let replaced = self.insert_entry(entry)?;
        if let Some(worker) = replaced.as_ref().and_then(|entry| entry.worker()) {
            worker.shutdown().await;
        }
        Ok(())
    }

    pub async fn insert(&self, source: Source) -> Result<()> {
        let entry = Arc::new(source.into_entry(self.options.max_concurrent_calls)?);
        let lifecycle_lock = self.lifecycle_lock(&entry_plugin_name(&entry))?;
        let _lifecycle_guard = lifecycle_lock.lock_owned().await;
        let replaced = self.insert_entry(entry)?;
        if let Some(worker) = replaced.as_ref().and_then(|entry| entry.worker()) {
            worker.shutdown().await;
        }
        Ok(())
    }

    fn insert_entry(&self, entry: Arc<SourceEntry>) -> Result<Option<Arc<SourceEntry>>> {
        let source_id = entry.source_id;
        let replaced = {
            let mut sources = self.write()?;
            sources.insert(source_id, entry)
        };
        if let Some(replaced) = &replaced {
            replaced.queue.close();
        }
        Ok(replaced)
    }

    pub async fn unload(&self, source_id: i64) -> Result<()> {
        loop {
            let entry = match self.read()?.get(&source_id).cloned() {
                Some(entry) => entry,
                None => return Ok(()),
            };
            let plugin_name = entry_plugin_name(&entry);
            let lifecycle_lock = self.lifecycle_lock(&plugin_name)?;
            let _lifecycle_guard = lifecycle_lock.lock_owned().await;
            let Some(entry) = self.read()?.get(&source_id).cloned() else {
                return Ok(());
            };
            if entry_plugin_name(&entry) != plugin_name {
                continue;
            }

            let worker = entry.worker();
            if let Some(worker) = worker.as_ref() {
                // Keep the registration present but stopped until physical
                // deletion succeeds. If deletion fails, resume this worker so
                // the Phase 1 unload-failure behavior remains transactional.
                worker.pause().await;
            }

            if let Some(plugin_path) = entry.plugin_path()
                && let Err(error) = std::fs::remove_file(plugin_path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                if let Some(worker) = worker.as_ref() {
                    worker.resume();
                }
                return Err(anyhow!(
                    "failed to remove extension {}: {error}",
                    plugin_path.display()
                ));
            }

            let removed = {
                let mut sources = self.write()?;
                if sources
                    .get(&source_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &entry))
                {
                    sources.remove(&source_id)
                } else {
                    None
                }
            };
            if removed.is_none() {
                if let Some(worker) = worker.as_ref() {
                    worker.shutdown().await;
                }
                continue;
            }
            entry.queue.close();
            if let Some(worker) = worker {
                worker.shutdown().await;
            }
            info!(
                "uninstalled extension {source_id} ({})",
                entry.source_name()
            );
            return Ok(());
        }
    }

    pub async fn remove(&self, source_id: i64) -> Result<()> {
        self.unload(source_id).await
    }

    pub fn get_version(&self, source_id: i64) -> Result<(String, String)> {
        let sources = self.read()?;
        let source = sources.get(&source_id).ok_or_else(missing_source_error)?;
        let rustc_version = source.rustc_version.clone();
        let lib_version = source.lib_version.clone();
        Ok((rustc_version, lib_version))
    }

    pub fn get_source_info(&self, source_id: i64) -> Result<SourceMetadata> {
        let entry = self.read()?.get(&source_id).cloned();
        if let Some(entry) = entry {
            Ok(entry.source_info.clone())
        } else {
            println!("Returning dummy source info");
            Ok(SourceMetadata::from(&dummy_source_info(source_id)))
        }
    }

    pub async fn filter_list(&self, source_id: i64) -> Result<Vec<Input>> {
        let entry = self.entry(source_id)?;
        self.call_blocking_entry(
            entry,
            ExtensionCall {
                operation: "filter_list",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::FilterList,
            decode_inputs,
            |extension| Ok(extension.filter_list()),
        )
        .await
    }

    pub async fn get_preferences(&self, source_id: i64) -> Result<Vec<Input>> {
        let entry = self.entry(source_id)?;
        self.call_blocking_entry(
            entry,
            ExtensionCall {
                operation: "get_preferences",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::GetPreferences,
            decode_inputs,
            |extension| extension.get_preferences(),
        )
        .await
    }

    pub async fn set_preferences(&self, source_id: i64, preferences: Vec<Input>) -> Result<()> {
        let plugin_name = entry_plugin_name(self.entry(source_id)?.as_ref());

        // The task owns the lifecycle guard so caller cancellation cannot
        // let an install pass the save while its worker request is still in
        // flight. Dropping the JoinHandle detaches rather than cancels it.
        let manager = self.clone();
        let task = tokio::spawn(async move {
            manager
                .set_preferences_for_plugin(source_id, plugin_name, preferences)
                .await
        });
        task.await
            .map_err(|error| anyhow!("preference save task failed: {error}"))?
    }

    async fn set_preferences_for_plugin(
        &self,
        source_id: i64,
        plugin_name: String,
        preferences: Vec<Input>,
    ) -> Result<()> {
        let lifecycle_lock = self.lifecycle_lock(&plugin_name)?;
        let _lifecycle_guard = lifecycle_lock.lock_owned().await;
        let entry = self.entry(source_id)?;
        ensure!(
            entry_plugin_name(&entry) == plugin_name,
            "source changed during preference save"
        );
        let path = self.preferences_path(source_id);
        tokio::fs::create_dir_all(self.dir.join("preferences")).await?;
        let temporary = TemporaryFile(self.unique_managed_path(&path, INSTALL_TEMP_PREFIX)?);
        let mut file = tokio::fs::File::create_new(&temporary.0).await?;
        match tokio::fs::metadata(&path).await {
            Ok(existing) => file.set_permissions(existing.permissions()).await?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        file.write_all(&serde_json::to_vec_pretty(&preferences)?)
            .await?;
        // tokio reports a failed write on flush, not on sync_all.
        file.flush().await?;
        // Otherwise a power cut after the rename can leave an empty file.
        file.sync_all().await?;
        drop(file);
        let saved = entry.worker().map(|worker| worker.preferences());
        self.apply_preferences(&entry, preferences).await?;
        if let Err(error) = tokio::fs::rename(&temporary.0, path).await {
            // Start the source again with the settings that are still saved.
            if let (Some(worker), Some(saved)) = (entry.worker(), saved) {
                worker.restart_with(saved).await;
            }
            return Err(error.into());
        }

        Ok(())
    }

    pub async fn get_popular_manga(
        &self,
        source_id: i64,
        page: i64,
    ) -> Result<Vec<tanoshi_lib::prelude::MangaInfo>> {
        self.call_blocking(
            source_id,
            ExtensionCall {
                operation: "get_popular_manga",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::GetPopularManga { page },
            decode_manga_list,
            move |extension| extension.get_popular_manga(page),
        )
        .await
    }

    pub async fn get_latest_manga(
        &self,
        source_id: i64,
        page: i64,
    ) -> Result<Vec<tanoshi_lib::prelude::MangaInfo>> {
        self.call_blocking(
            source_id,
            ExtensionCall {
                operation: "get_latest_manga",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::GetLatestManga { page },
            decode_manga_list,
            move |extension| extension.get_latest_manga(page),
        )
        .await
    }

    pub async fn search_manga(
        &self,
        source_id: i64,
        page: i64,
        query: Option<String>,
        filters: Option<Vec<Input>>,
    ) -> Result<Vec<tanoshi_lib::prelude::MangaInfo>> {
        self.call_blocking(
            source_id,
            ExtensionCall {
                operation: "search_manga",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::SearchManga {
                page,
                query: query.clone(),
                filters: filters.clone(),
            },
            decode_manga_list,
            move |extension| extension.search_manga(page, query, filters),
        )
        .await
    }

    pub async fn get_manga_detail(
        &self,
        source_id: i64,
        path: String,
    ) -> Result<tanoshi_lib::prelude::MangaInfo> {
        self.call_blocking(
            source_id,
            ExtensionCall {
                operation: "get_manga_detail",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::GetMangaDetail { path: path.clone() },
            decode_manga,
            move |extension| extension.get_manga_detail(path),
        )
        .await
    }

    pub async fn get_chapters(
        &self,
        source_id: i64,
        path: String,
    ) -> Result<Vec<tanoshi_lib::prelude::ChapterInfo>> {
        self.call_blocking(
            source_id,
            ExtensionCall {
                operation: "get_chapters",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::GetChapters { path: path.clone() },
            decode_chapters,
            move |extension| extension.get_chapters(path),
        )
        .await
    }

    pub async fn get_pages(&self, source_id: i64, path: String) -> Result<Vec<String>> {
        self.call_blocking(
            source_id,
            ExtensionCall {
                operation: "get_pages",
                timeout: self.options.metadata_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::GetPages { path: path.clone() },
            decode_pages,
            move |extension| extension.get_pages(path),
        )
        .await
    }

    pub async fn get_image_bytes(&self, source_id: i64, url: String) -> Result<Bytes> {
        self.call_blocking(
            source_id,
            ExtensionCall {
                operation: "get_image_bytes",
                timeout: self.options.image_timeout,
                quarantine_on_panic: false,
            },
            WorkerRequest::GetImageBytes { url: url.clone() },
            decode_image,
            move |extension| extension.get_image_bytes(url),
        )
        .await
    }
}

#[cfg(test)]
#[path = "manager/queue_tests.rs"]
mod queue_tests;

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll, Waker},
        time::Duration,
    };

    use anyhow::{Result, bail};
    use bytes::Bytes;
    use tanoshi_lib::prelude::{ChapterInfo, Extension, Input, Lang, MangaInfo, SourceInfo};
    use tokio::sync::{Semaphore, oneshot};

    use crate::prelude::Source;

    use super::{ExtensionManager, UNIQUE_PATH_COUNTER};

    #[test]
    fn timeout_bursts_do_not_count_toward_worker_quarantine() {
        use super::{SourceAdmission, SourceHealth, WorkerCallError, WorkerErrorKind};
        let health = SourceHealth::new();
        for _ in 0..8 {
            assert!(!ExtensionManager::record_worker_failure(
                &health,
                &WorkerCallError::Timeout,
                true
            ));
        }
        assert_eq!(health.admission(), SourceAdmission::Allowed);
        let panic = WorkerCallError::Remote {
            kind: WorkerErrorKind::Panic,
            message: "fixture panic".into(),
        };
        assert!(!ExtensionManager::record_worker_failure(
            &health, &panic, false
        ));
        assert!(!ExtensionManager::record_worker_failure(
            &health, &panic, false
        ));
        assert!(ExtensionManager::record_worker_failure(
            &health, &panic, false
        ));
        assert_eq!(health.admission(), SourceAdmission::Quarantined);
    }

    struct PreferenceExtension {
        source_id: i64,
        calls: Arc<AtomicUsize>,
    }

    impl Extension for PreferenceExtension {
        fn get_source_info(&self) -> SourceInfo {
            SourceInfo {
                id: self.source_id,
                name: "Race Source".to_string(),
                url: String::new(),
                version: "test",
                icon: "",
                languages: Lang::All,
                nsfw: false,
            }
        }

        fn set_preferences(&mut self, _preferences: Vec<Input>) -> Result<()> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn get_popular_manga(&self, _page: i64) -> Result<Vec<MangaInfo>> {
            bail!("unused test operation")
        }

        fn get_latest_manga(&self, _page: i64) -> Result<Vec<MangaInfo>> {
            bail!("unused test operation")
        }

        fn search_manga(
            &self,
            _page: i64,
            _query: Option<String>,
            _filters: Option<Vec<Input>>,
        ) -> Result<Vec<MangaInfo>> {
            bail!("unused test operation")
        }

        fn get_manga_detail(&self, _path: String) -> Result<MangaInfo> {
            bail!("unused test operation")
        }

        fn get_chapters(&self, _path: String) -> Result<Vec<ChapterInfo>> {
            bail!("unused test operation")
        }

        fn get_pages(&self, _path: String) -> Result<Vec<String>> {
            bail!("unused test operation")
        }

        fn get_image_bytes(&self, _url: String) -> Result<Bytes> {
            bail!("unused test operation")
        }
    }

    fn preference_entry(
        source_id: i64,
        calls: Arc<AtomicUsize>,
        plugin_path: &std::path::Path,
    ) -> Arc<crate::prelude::SourceEntry> {
        Arc::new(
            Source::from(Box::new(PreferenceExtension { source_id, calls }))
                .with_plugin_path(plugin_path.to_path_buf())
                .into_entry(1)
                .unwrap(),
        )
    }

    #[tokio::test]
    async fn cancelled_caller_does_not_drop_supervised_resources() {
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = semaphore.clone().acquire_owned().await.unwrap();
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();

        let caller = tokio::spawn(ExtensionManager::await_call_supervisor(
            1,
            "test source".to_string(),
            "test_operation",
            async move {
                let _ = started_tx.send(());
                let _ = release_rx.await;
                drop(permit);
                Ok(())
            },
        ));
        started_rx.await.unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());

        assert!(
            tokio::time::timeout(Duration::from_millis(20), semaphore.clone().acquire_owned(),)
                .await
                .is_err(),
            "caller cancellation released the supervised permit early"
        );

        release_tx.send(()).unwrap();
        let recovered_permit =
            tokio::time::timeout(Duration::from_secs(1), semaphore.acquire_owned())
                .await
                .expect("supervised permit was not released after completion")
                .unwrap();
        drop(recovered_permit);
    }

    #[tokio::test]
    async fn preference_save_waits_for_install_and_targets_replacement_entry() {
        let test_id = UNIQUE_PATH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-vm-preference-install-race-{}-{test_id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let manager = ExtensionManager::new(&dir);
        let plugin_path = dir.join("race.so");
        let old_calls = Arc::new(AtomicUsize::new(0));
        let old_entry = preference_entry(1, old_calls.clone(), &plugin_path);
        manager.insert_entry(old_entry).unwrap();

        let lifecycle_lock = manager.lifecycle_lock("race").unwrap();
        let lifecycle_guard = lifecycle_lock.lock_owned().await;
        let preferences = vec![Input::Text {
            name: "token".to_string(),
            state: Some("new value".to_string()),
        }];
        let mut preference_save = Box::pin(manager.set_preferences(1, preferences));
        let mut context = Context::from_waker(Waker::noop());
        assert!(
            matches!(preference_save.as_mut().poll(&mut context), Poll::Pending),
            "preference save did not wait for the plugin lifecycle lock"
        );

        let new_calls = Arc::new(AtomicUsize::new(0));
        let new_entry = preference_entry(1, new_calls.clone(), &plugin_path);
        manager.insert_entry(new_entry).unwrap();
        drop(lifecycle_guard);

        preference_save.await.unwrap();
        assert_eq!(old_calls.load(Ordering::Relaxed), 0);
        assert_eq!(new_calls.load(Ordering::Relaxed), 1);
        assert!(dir.join("preferences/1.json").is_file());

        std::fs::remove_dir_all(dir).unwrap();
    }
}
