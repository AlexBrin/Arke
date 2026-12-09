//! Архивы как каталоги с записью поддерживаемых ZIP и без распаковки при переходах

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use rust_i18n::t;

use super::{ExtractOptions, archive_kind, extract, list_path, safe_relative_path};
use crate::fs::{ChangeCallback, DirIter, Fs, ReadSeek, WatchCallback};
use crate::{Entry, EntryKind};

const CACHE_TTL: Duration = Duration::from_secs(300);
const CACHE_ARCHIVES: usize = 8;
const MAX_ITEMS: usize = 1_000_000;
/// Ограничивает временную распаковку файла для открытия и предпросмотра
pub(super) const MAX_FILE_SIZE: u64 = 512 * 1024 * 1024;

type Decoder = dyn Fn(&[u8]) -> String + Send + Sync;

struct Catalog {
    writable: bool,
    size: u64,
    modified: Option<SystemTime>,
    loaded: Instant,
    entries: BTreeMap<PathBuf, Entry>,
    copies: Mutex<HashMap<PathBuf, PathBuf>>,
}

/// ArchiveFs добавляет навигацию внутри локальных архивов к существующей файловой системе
pub struct ArchiveFs {
    inner: Arc<dyn Fs>,
    decode: Arc<Decoder>,
    catalogs: Mutex<HashMap<PathBuf, Arc<Catalog>>>,
    roots: Mutex<HashMap<PathBuf, bool>>,
    external: Mutex<HashMap<PathBuf, Arc<Mutex<WorkingCopy>>>>,
    recovery_dir: Option<PathBuf>,
    // Внешнее приложение может удерживать копию после перехода в другую вкладку
    copies: Mutex<Vec<tempfile::TempDir>>,
}

struct WorkingCopy {
    local: PathBuf,
    hash: [u8; 32],
    version: super::edit::Version,
    manifest: Option<PathBuf>,
}

impl ArchiveFs {
    /// New создаёт слой архивов, декодер должен совпадать с используемым при распаковке
    pub fn new(inner: Arc<dyn Fs>, decode: Arc<Decoder>) -> Self {
        Self {
            inner,
            decode,
            catalogs: Mutex::new(HashMap::new()),
            roots: Mutex::new(HashMap::new()),
            external: Mutex::new(HashMap::new()),
            recovery_dir: None,
            copies: Mutex::new(Vec::new()),
        }
    }

    /// Задаёт каталог восстановления рабочих копий без обращения к файловой системе
    #[must_use]
    pub fn with_recovery_dir(mut self, directory: Option<PathBuf>) -> Self {
        self.recovery_dir = directory;
        self
    }

    fn locate(&self, path: &Path) -> Option<PathBuf> {
        path.ancestors().find_map(|candidate| {
            archive_kind(candidate.file_name()?.to_str()?)?;
            self.inner
                .stat(candidate)
                .is_ok_and(|entry| !entry.is_dir_like())
                .then(|| candidate.to_path_buf())
        })
    }

    fn catalog(&self, archive: &Path) -> io::Result<Arc<Catalog>> {
        let stat = self.inner.stat(archive)?;
        if let Some(catalog) = self.catalogs.lock().get(archive).cloned()
            && catalog.loaded.elapsed() < CACHE_TTL
            && catalog.size == stat.size
            && catalog.modified == stat.modified
        {
            return Ok(catalog);
        }
        let kind = archive_kind(&archive.file_name().unwrap_or_default().to_string_lossy())
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let listing = list_path(kind, archive, MAX_ITEMS, &*self.decode)
            .map_err(|error| io::Error::other(error.to_string()))?;
        if !listing.complete || listing.files.saturating_add(listing.dirs) > MAX_ITEMS {
            return Err(too_large());
        }
        let mut entries = BTreeMap::<PathBuf, Entry>::new();
        for item in listing.items {
            let Some(relative) = safe_relative_path(item.path.as_bytes(), &*self.decode) else {
                continue;
            };
            let name = relative.file_name().unwrap_or_default().to_string_lossy();
            let kind = if item.is_dir {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            if let Some(existing) = entries.get(&relative) {
                if !existing.is_dir_like() || !item.is_dir {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        t!("archive.ambiguous_path").into_owned(),
                    ));
                }
            } else {
                entries.insert(
                    relative.clone(),
                    Entry::new(name.as_ref(), kind, item.size, None, 0),
                );
            }
            for parent in relative
                .ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty())
            {
                if entries
                    .get(parent)
                    .is_some_and(|entry| !entry.is_dir_like())
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        t!("archive.ambiguous_path").into_owned(),
                    ));
                }
                entries.entry(parent.to_path_buf()).or_insert_with(|| {
                    Entry::new(
                        parent
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .as_ref(),
                        EntryKind::Dir,
                        0,
                        None,
                        0,
                    )
                });
            }
        }
        let after = self.inner.stat(archive)?;
        if after.size != stat.size || after.modified != stat.modified {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                t!("archive.changed").into_owned(),
            ));
        }
        let catalog = Arc::new(Catalog {
            writable: super::edit::writable(archive),
            size: stat.size,
            modified: stat.modified,
            loaded: Instant::now(),
            entries,
            copies: Mutex::new(HashMap::new()),
        });
        let mut catalogs = self.catalogs.lock();
        catalogs.retain(|_, value| value.loaded.elapsed() < CACHE_TTL);
        if catalogs.len() >= CACHE_ARCHIVES
            && let Some(oldest) = catalogs
                .iter()
                .min_by_key(|(_, value)| value.loaded)
                .map(|(key, _)| key.clone())
        {
            catalogs.remove(&oldest);
        }
        catalogs.insert(archive.to_path_buf(), Arc::clone(&catalog));
        drop(catalogs);
        self.roots
            .lock()
            .insert(archive.to_path_buf(), catalog.writable);
        Ok(catalog)
    }

    fn materialize(&self, path: &Path, max: u64) -> io::Result<PathBuf> {
        let Some(archive) = self.locate(path) else {
            return self.inner.local_path(path);
        };
        if archive == path {
            return Ok(path.to_path_buf());
        }
        let relative = path.strip_prefix(&archive).map_err(io::Error::other)?;
        let catalog = self.catalog(&archive)?;
        let entry = catalog
            .entries
            .get(relative)
            .ok_or(io::ErrorKind::NotFound)?;
        if entry.is_dir_like() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        if entry.size > max.min(MAX_FILE_SIZE) {
            return Err(too_large());
        }
        let mut copies = catalog.copies.lock();
        if let Some(copy) = copies.get(relative) {
            return Ok(copy.clone());
        }
        let temp = tempfile::tempdir()?;
        let cancel = AtomicBool::new(false);
        let kind = archive_kind(&archive.file_name().unwrap_or_default().to_string_lossy())
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let summary = extract(
            &archive,
            temp.path(),
            kind,
            &ExtractOptions {
                only: Some(relative),
                cancel: &cancel,
                progress: &|_| {},
                decode_legacy: &*self.decode,
                password: None,
                workers: 1,
            },
        )
        .map_err(|error| io::Error::other(error.to_string()))?;
        let copy = temp.path().join(relative);
        if summary.files != 1 || !copy.is_file() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let after = self.inner.stat(&archive)?;
        if after.size != catalog.size || after.modified != catalog.modified {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                t!("archive.changed").into_owned(),
            ));
        }
        self.copies.lock().push(temp);
        copies.insert(relative.to_path_buf(), copy.clone());
        drop(copies);
        Ok(copy)
    }
}

fn too_large() -> io::Error {
    io::Error::other(t!("io.too_large").into_owned())
}

impl Fs for ArchiveFs {
    fn archive_root(&self, path: &Path) -> Option<PathBuf> {
        self.roots
            .lock()
            .keys()
            .find(|archive| path.starts_with(archive))
            .cloned()
    }

    fn archive_writable(&self, path: &Path) -> bool {
        let Some(root) = self.archive_root(path) else {
            return false;
        };
        self.roots.lock().get(&root).copied().unwrap_or(false)
    }

    fn edit_archive(
        &self,
        archive: &Path,
        edits: &[super::edit::Edit],
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> io::Result<()> {
        super::edit::update(archive, edits, cancel, progress)?;
        self.catalogs.lock().remove(archive);
        // Перезагрузка восстанавливает возможности записи для других открытых вкладок
        // Фиксация уже завершена, ошибка повторного чтения не отменяет успешную запись
        let _ = self.catalog(archive);
        Ok(())
    }

    fn save_archive_changes(
        &self,
        path: &Path,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> io::Result<usize> {
        self.save_working_copies(path, cancel, progress)
    }
    fn is_archive_path(&self, path: &Path) -> bool {
        self.roots
            .lock()
            .keys()
            .any(|archive| path.starts_with(archive))
    }

    fn local_path(&self, path: &Path) -> io::Result<PathBuf> {
        let Some(root) = self.archive_root(path).or_else(|| self.locate(path)) else {
            return self.inner.local_path(path);
        };
        if root == path {
            return self.inner.local_path(path);
        }
        if !self.catalog(&root)?.writable {
            return self.materialize(path, MAX_FILE_SIZE);
        }
        self.recover_working_copies(&root)?;
        let existing = self.external.lock().get(path).cloned();
        if let Some(existing) = existing {
            return Ok(existing.lock().local.clone());
        }
        let local = self.materialize(path, MAX_FILE_SIZE)?;
        if let Some(archive) = self.archive_root(path)
            && archive != path
            && self.archive_writable(path)
        {
            let mut copy = WorkingCopy {
                hash: super::edit::digest(&local)?,
                version: super::edit::content_version(&local)?,
                local: local.clone(),
                manifest: None,
            };
            self.persist_working_copy(path, &mut copy)?;
            let local = copy.local.clone();
            self.external
                .lock()
                .insert(path.to_path_buf(), Arc::new(Mutex::new(copy)));
            return Ok(local);
        }
        Ok(local)
    }

    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        crate::fs::debug_assert_not_ui_thread("archive read_dir", path);
        let original = match self.inner.read_dir(path) {
            Ok(entries) => return Ok(entries),
            Err(error) => error,
        };
        let archive = self.locate(path).ok_or(original)?;
        self.roots.lock().entry(archive.clone()).or_insert(false);
        let catalog = self.catalog(&archive)?;
        let relative = path.strip_prefix(&archive).map_err(io::Error::other)?;
        if !relative.as_os_str().is_empty()
            && !catalog
                .entries
                .get(relative)
                .is_some_and(Entry::is_dir_like)
        {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let entries: Vec<_> = catalog
            .entries
            .iter()
            .filter(|(key, _)| key.parent() == Some(relative))
            .map(|(_, entry)| Ok(entry.clone()))
            .collect();
        Ok(Box::new(entries.into_iter()))
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        if let Ok(entry) = self.inner.stat(path) {
            return Ok(entry);
        }
        let archive = self.locate(path).ok_or(io::ErrorKind::NotFound)?;
        let catalog = self.catalog(&archive)?;
        let relative = path.strip_prefix(&archive).map_err(io::Error::other)?;
        catalog
            .entries
            .get(relative)
            .cloned()
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn listed_name(&self, path: &Path) -> Option<String> {
        self.inner.listed_name(path)
    }

    fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.inner.watch(path, on_event)
    }

    fn watch_changes(&self, path: &Path, on_change: ChangeCallback) -> io::Result<Box<dyn Send>> {
        self.inner.watch_changes(path, on_change)
    }

    fn watch_tree(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.inner.watch_tree(path, on_event)
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        let local = self.materialize(path, max_len)?;
        self.inner.read(&local, max_len)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        let local = self.materialize(path, MAX_FILE_SIZE)?;
        self.inner.read_head(&local, len)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.inner.open(&self.materialize(path, MAX_FILE_SIZE)?)
    }

    fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.inner
            .open_sequential(&self.materialize(path, MAX_FILE_SIZE)?)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.inner.read_link(path)
    }
}

#[cfg(test)]
mod tests;
mod working;
