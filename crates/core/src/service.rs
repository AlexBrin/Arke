//! Background directory service: listing and watching run on background threads and
//! report through `Sink`.
//!
//! Each navigation bumps the generation; threads check it in their loops and quit when
//! stale, without sending results. Every request gets a fresh thread, so an old request
//! stuck in network I/O never blocks a new one (the stuck thread exits after the OS timeout).
//!
//! Network locations (when a [`NetProbe`] is set):
//! - The server is probed while listing; if it is definitely unreachable we fail right away
//!   instead of waiting for the SMB timeout.
//! - Recently listed network folders are remembered and shown first (`cached`) on revisit,
//!   then replaced by fresh contents, so they stay visible if the server goes away.
//! - SMB watching sometimes misses events, but we don't poll (it keeps NAS disks awake and
//!   generates traffic). [`DirService::recheck`] (Arke regains focus) relists once, diffs
//!   against the last listing and sends only the differences.
//!
//! Watching sleeps until something happens: a change, a recheck request, or the folder being
//! left (navigating or cancelling stops it). Every watched folder shares one thread that batches
//! changes into deltas (`watch_hub`), and the OS side shares one too (`winfs`), so a tab in the
//! background costs no thread of its own and nothing while its folder doesn't change, and its
//! list stays current.

mod watch_hub;

use parking_lot::Mutex;
use rust_i18n::t;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::entry::Entry;
use crate::fs::{Change, Fs};
use crate::model::Delta;
use crate::net::{FailKind, NetProbe};
use crate::sort::SortSpec;

/// Request generation; bumped by every navigation so stale results can be dropped.
pub type Gen = u64;

/// Options for [`DirService::navigate`].
#[derive(Clone, Copy, Debug)]
pub struct ListOptions {
    /// Order of the entries in each snapshot.
    pub sort: SortSpec,
    /// Include hidden items (see [`Entry::concealed`]).
    pub show_hidden: bool,
    /// Watch the directory for changes.
    pub watch: bool,
    /// Answer a folder shortcut with [`IoEvent::FolderShortcut`] instead of its contents.
    pub follow_shortcut: bool,
}

/// Result of a directory request, delivered to the [`Sink`].
#[derive(Debug)]
pub enum IoEvent {
    /// Listing snapshot (sorted and filtered). `complete == false` means still streaming.
    Listing {
        /// Request this snapshot answers.
        generation: Gen,
        /// Directory listed.
        path: PathBuf,
        /// Visible entries so far, sorted by `sorted_by`.
        entries: Arc<Vec<Entry>>,
        /// Order of `entries`.
        sorted_by: SortSpec,
        /// Final snapshot for this generation; later changes arrive as `Delta`.
        complete: bool,
        /// Entries left out as hidden.
        hidden_count: usize,
        /// How long listing and sorting took.
        timing: ListTiming,
        /// Last known contents of a network folder (fresh ones still on the way).
        cached: bool,
    },
    /// Listing failed (folder gone, access denied, server unreachable...).
    ListFailed {
        /// Request that failed.
        generation: Gen,
        /// Directory that could not be listed.
        path: PathBuf,
        /// Localized message for display.
        error: String,
        /// Decides which action the UI offers.
        kind: FailKind,
    },
    /// The path is a file, not a folder (typed or pasted in the path bar, passed on the command
    /// line...). The UI opens it and shows its folder instead, like Explorer.
    IsFile {
        /// Request this answers.
        generation: Gen,
        /// The file.
        path: PathBuf,
    },
    /// The folder is a Windows folder shortcut (`desktop.ini` + `target.lnk`). The UI resolves
    /// `target.lnk` and navigates to (or shells) its target instead.
    FolderShortcut {
        /// Request this answers.
        generation: Gen,
        /// The shortcut folder.
        path: PathBuf,
    },
    /// Changes in the listed directory, found by watching.
    Delta {
        /// Listing these changes apply to.
        generation: Gen,
        /// The changes, to apply with [`crate::DirModel::apply_delta`].
        delta: Delta,
    },
    /// The watcher overflowed or saw too many changes; relist.
    NeedsRescan {
        /// Listing that must be redone.
        generation: Gen,
    },
}

/// Timing of one listing snapshot.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListTiming {
    /// Time spent enumerating (including per-entry metadata).
    pub enumerate: Duration,
    /// Time spent sorting.
    pub sort: Duration,
    /// Time from the request to this snapshot.
    pub total: Duration,
}

/// Receives [`IoEvent`]s on background threads.
pub type Sink = Arc<dyn Fn(IoEvent) + Send + Sync>;

/// Lists and watches directories on background threads (see the module docs).
pub struct DirService {
    fs: Arc<dyn Fs>,
    current: Arc<AtomicU64>,
    sink: Sink,
    probe: Option<Arc<dyn NetProbe>>,
    cache: Arc<Mutex<NetCache>>,
    /// Recheck trigger for the current network folder ([`DirService::recheck`]).
    recheck: Arc<Mutex<Option<flume::Sender<()>>>>,
    /// The current folder's watch, to stop when it is left.
    watch_stop: Arc<Mutex<Option<watch_hub::WatchId>>>,
    /// How often watch and recheck threads woke up (tests check they don't poll).
    #[cfg(test)]
    wakeups: Arc<std::sync::atomic::AtomicUsize>,
}

/// Number of network folders remembered.
const NET_CACHE_DIRS: usize = 32;
/// Folders with more entries are not remembered (memory, and they are slow to list anyway).
const NET_CACHE_MAX_ENTRIES: usize = 50_000;
/// Network folders with more entries are not rechecked (every recheck transfers the whole listing).
const NET_RECHECK_MAX_ENTRIES: usize = 10_000;

/// Recently listed network folders (memory only).
#[derive(Default)]
struct NetCache {
    dirs: HashMap<String, Cached>,
    /// Oldest first.
    order: VecDeque<String>,
}

struct Cached {
    entries: Arc<Vec<Entry>>,
    sorted_by: SortSpec,
    show_hidden: bool,
    /// Hiding rules version used when filtering.
    rules: u32,
    hidden_count: usize,
}

impl NetCache {
    fn get(&self, path: &Path, show_hidden: bool) -> Option<(Arc<Vec<Entry>>, SortSpec, usize)> {
        let c = self.dirs.get(&crate::path::key(path))?;
        (c.show_hidden == show_hidden && c.rules == crate::entry::hidden_rules_version())
            .then(|| (Arc::clone(&c.entries), c.sorted_by, c.hidden_count))
    }

    fn put(&mut self, path: &Path, cached: Cached) {
        let key = crate::path::key(path);
        self.order.retain(|k| *k != key);
        self.order.push_back(key.clone());
        self.dirs.insert(key, cached);
        while self.order.len() > NET_CACHE_DIRS {
            if let Some(old) = self.order.pop_front() {
                self.dirs.remove(&old);
            }
        }
    }
}

/// Which of probe and listing reached a verdict first.
const OUTCOME_PENDING: u8 = 0;
const OUTCOME_LISTED: u8 = 1;
const OUTCOME_FAILED: u8 = 2;

/// Streaming snapshot interval: slow (network) directories send what they have so far this often.
pub const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(200);
/// Debounce for coalescing watch events.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(120);
/// Maximum delay while events keep arriving.
const WATCH_MAX_LATENCY: Duration = Duration::from_millis(500);
/// A coalesced batch with more changes than this requests a relist instead.
const WATCH_MAX_BATCH: usize = 512;

impl DirService {
    /// Creates the service without network handling (see [`Self::with_probe`]); spawns nothing yet.
    pub fn new(fs: Arc<dyn Fs>, sink: Sink) -> Self {
        Self {
            fs,
            current: Arc::new(AtomicU64::new(0)),
            sink,
            probe: None,
            cache: Arc::default(),
            recheck: Arc::default(),
            watch_stop: Arc::default(),
            #[cfg(test)]
            wakeups: Arc::default(),
        }
    }

    /// If the current folder is on the network, relists it and sends differences (call when
    /// Arke regains focus). Returns without touching the network; listing runs in the background.
    pub fn recheck(&self) {
        if let Some(tx) = self.recheck.lock().as_ref() {
            let _ = tx.try_send(());
        }
    }

    /// Enables network handling (server probing, remembering network folders).
    #[must_use]
    pub fn with_probe(mut self, probe: Arc<dyn NetProbe>) -> Self {
        self.probe = Some(probe);
        self
    }

    /// Generation of the latest [`Self::navigate`]; events with other generations are stale.
    pub fn current_gen(&self) -> Gen {
        self.current.load(Ordering::Acquire)
    }

    /// Starts listing `path`. Returns the new generation immediately and does no I/O itself.
    pub fn navigate(&self, path: PathBuf, opts: ListOptions) -> Gen {
        let generation = self.current.fetch_add(1, Ordering::AcqRel) + 1;
        self.stop_threads();
        let job = Job {
            generation,
            fs: Arc::clone(&self.fs),
            current: Arc::clone(&self.current),
            sink: Arc::clone(&self.sink),
            probe: self.probe.clone(),
            cache: Arc::clone(&self.cache),
            recheck: Arc::clone(&self.recheck),
            watch_stop: Arc::clone(&self.watch_stop),
            #[cfg(test)]
            wakeups: Arc::clone(&self.wakeups),
            outcome: Arc::new(AtomicU8::new(OUTCOME_PENDING)),
        };
        let requested_at = Instant::now();
        let spawn = std::thread::Builder::new()
            .name(format!("list-{generation}"))
            .spawn(move || {
                // A bug in background work must not take down the app: a panic becomes a listing
                // failure.
                let failed = job.clone();
                let shown = path.clone();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    job.list_dir(path, opts, requested_at);
                }));
                if result.is_err() {
                    failed.send(IoEvent::ListFailed {
                        generation,
                        path: shown,
                        error: t!("io.internal").into_owned(),
                        kind: FailKind::Other,
                    });
                }
            });
        if let Err(err) = spawn {
            log::error!("failed to spawn listing thread: {err}");
        }
        generation
    }

    /// Invalidates all current background work (e.g. when closing the window).
    pub fn cancel(&self) {
        self.current.fetch_add(1, Ordering::AcqRel);
        self.stop_threads();
    }

    /// Stops the previous folder's watch and wakes its recheck thread to quit (call after bumping
    /// the generation: a watch that registers later sees it is stale and stops by itself).
    fn stop_threads(&self) {
        // Dropping the sender ends the recheck thread's wait.
        drop(self.recheck.lock().take());
        let stop = self.watch_stop.lock().take();
        if let Some(id) = stop
            && let Some(hub) = watch_hub::hub()
        {
            let _ = hub.send(watch_hub::Msg::Stop(id));
        }
    }

    /// How often this service's watch and recheck threads have woken up so far.
    #[cfg(test)]
    fn wakeups(&self) -> usize {
        self.wakeups.load(Ordering::Relaxed)
    }
}

impl Drop for DirService {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Clone)]
struct Job {
    generation: Gen,
    fs: Arc<dyn Fs>,
    current: Arc<AtomicU64>,
    sink: Sink,
    probe: Option<Arc<dyn NetProbe>>,
    cache: Arc<Mutex<NetCache>>,
    recheck: Arc<Mutex<Option<flume::Sender<()>>>>,
    watch_stop: Arc<Mutex<Option<watch_hub::WatchId>>>,
    #[cfg(test)]
    wakeups: Arc<std::sync::atomic::AtomicUsize>,
    /// Whether probe or listing decided first; if the probe found the server down, the listing is
    /// not sent.
    outcome: Arc<AtomicU8>,
}

impl Job {
    fn is_stale(&self) -> bool {
        self.current.load(Ordering::Acquire) != self.generation
    }

    fn send(&self, event: IoEvent) {
        if !self.is_stale() {
            (self.sink)(event);
        }
    }

    /// Whether the listing may still be sent (not if the probe already failed). The first send
    /// marks it listed.
    fn claim_listing(&self) -> bool {
        match self.outcome.compare_exchange(
            OUTCOME_PENDING,
            OUTCOME_LISTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => true,
            Err(now) => now == OUTCOME_LISTED,
        }
    }

    /// Reports failure (from probe or listing; only the first verdict is sent).
    fn fail(&self, path: PathBuf, error: String, kind: FailKind) {
        if self
            .outcome
            .compare_exchange(
                OUTCOME_PENDING,
                OUTCOME_FAILED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.send(IoEvent::ListFailed {
                generation: self.generation,
                path,
                error,
                kind,
            });
        }
    }

    /// Whether `path` is a file (or a link to one) rather than a folder.
    fn is_file(&self, path: &Path) -> bool {
        !self.is_stale() && self.fs.stat(path).is_ok_and(|e| !e.is_dir_like())
    }

    /// Reports that the path is a file (unless the probe already failed it).
    fn found_file(&self, path: PathBuf) {
        if self
            .outcome
            .compare_exchange(
                OUTCOME_PENDING,
                OUTCOME_FAILED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.send(IoEvent::IsFile {
                generation: self.generation,
                path,
            });
        }
    }

    /// Network folder: sends the last contents first while probing the server, failing fast if
    /// it is unreachable. Returns whether cached contents were sent.
    fn start_network(
        &self,
        path: &Path,
        unc: &Path,
        opts: ListOptions,
        requested_at: Instant,
    ) -> bool {
        let cached = self.cache.lock().get(path, opts.show_hidden);
        let shown = if let Some((entries, sorted_by, hidden_count)) = cached {
            let entries = if sorted_by == opts.sort {
                entries
            } else {
                Arc::new(resort(&entries, opts.sort))
            };
            self.send(IoEvent::Listing {
                generation: self.generation,
                path: path.to_path_buf(),
                entries,
                sorted_by: opts.sort,
                complete: false,
                hidden_count,
                timing: ListTiming {
                    total: requested_at.elapsed(),
                    ..ListTiming::default()
                },
                cached: true,
            });
            true
        } else {
            false
        };
        if let (Some(probe), Some(server)) = (self.probe.clone(), crate::net::server_of(unc)) {
            let job = self.clone();
            let path = path.to_path_buf();
            let _ = std::thread::Builder::new()
                .name(format!("probe-{}", self.generation))
                .spawn(move || {
                    let reach = probe.reach(&server);
                    // Only a server whose name resolves but doesn't answer is reported before the
                    // listing ends. A name the probe can't resolve may still work for Windows'
                    // network redirector (NetBIOS-only names, #262): the listing decides.
                    let down = reach == crate::net::Reach::Down;
                    if let Some(error) = down
                        .then(|| crate::net::describe_reach(reach, &server))
                        .flatten()
                    {
                        log::info!("{server} unreachable ({reach:?}), not waiting for listing");
                        job.fail(path, error, FailKind::Offline);
                    }
                });
        }
        shown
    }

    /// Starts listing `path`: its entries, or for `\\server` its shares (there is no folder to
    /// list; the bool says so). On failure reports it (or that `path` is a file) and returns
    /// `None`.
    fn open_listing(&self, path: &Path, network: bool) -> Option<(crate::fs::DirIter, bool)> {
        let server = self.probe.as_ref().zip(crate::net::share_server(path));
        let listed = match server {
            Some((probe, server)) => probe.shares(server).map(|shares| -> crate::fs::DirIter {
                Box::new(crate::net::share_entries(&shares).into_iter().map(Ok))
            }),
            None => self.fs.read_dir(path),
        };
        match listed {
            Ok(iter) => Some((iter, server.is_some())),
            Err(err) => {
                let (error, kind) = crate::net::describe(&err, network);
                // A file (a path typed or pasted in full): the UI opens it instead.
                if kind == FailKind::Other
                    && server.is_none()
                    && !self.fs.is_archive_path(path)
                    && self.is_file(path)
                {
                    self.found_file(path.to_path_buf());
                } else {
                    self.fail(path.to_path_buf(), error, kind);
                }
                None
            }
        }
    }

    /// Whether `path` is a folder shortcut (`desktop.ini` naming the folder-shortcut class and
    /// `target.lnk`, both seen in its listing as `markers`), answered with
    /// [`IoEvent::FolderShortcut`] instead of a listing. `desktop.ini` is read only then.
    fn answered_as_folder_shortcut(&self, markers: u8, path: &Path) -> bool {
        if markers != crate::folder_shortcut::BOTH_MARKERS
            || !self
                .fs
                .read(&path.join("desktop.ini"), 64 * 1024)
                .is_ok_and(|bytes| crate::folder_shortcut::is_folder_shortcut_bytes(&bytes))
        {
            return false;
        }
        if let Some(id) = self.watch_stop.lock().take()
            && let Some(hub) = watch_hub::hub()
        {
            let _ = hub.send(watch_hub::Msg::Stop(id));
        }
        if !self.is_stale() {
            self.send(IoEvent::FolderShortcut {
                generation: self.generation,
                path: path.to_path_buf(),
            });
        }
        true
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one pass: list, watch, snapshot, sort, answer"
    )]
    fn list_dir(self, path: PathBuf, opts: ListOptions, requested_at: Instant) {
        let generation = self.generation;
        let unc = self.probe.as_ref().and_then(|p| p.unc(&path));
        let network = unc.is_some();
        let showed_cache = unc
            .as_deref()
            .is_some_and(|unc| self.start_network(&path, unc, opts, requested_at));
        let start = Instant::now();
        if network && let Some(Err(err)) = self.probe.as_ref().and_then(|p| p.reconnect(&path)) {
            let (error, kind) = crate::net::describe(&err, network);
            self.fail(path, error, kind);
            return;
        }
        let Some((iter, shares)) = self.open_listing(&path, network) else {
            return;
        };
        if self.is_stale() || !self.claim_listing() {
            return;
        }
        // A server's share list can't be watched (F5 relists it).
        let opts = ListOptions {
            watch: opts.watch && !shares && !self.fs.is_archive_path(&path),
            follow_shortcut: opts.follow_shortcut && !self.fs.is_archive_path(&path),
            ..opts
        };

        // Start watching during the listing so changes made meanwhile aren't missed
        // (the UI queues them until the full snapshot arrives).
        if opts.watch {
            let job = self.clone();
            let dir = path.clone();
            let _ = std::thread::Builder::new()
                .name(format!("watch-{generation}"))
                .spawn(move || job.watch_dir(&dir, opts.show_hidden));
        }

        let mut markers = 0u8;
        let mut entries: Vec<Entry> = Vec::new();
        // Entries up to here have their name order keys (made before each snapshot is cloned, so
        // each key is made once).
        let mut keyed = 0usize;
        let mut hidden_count = 0usize;
        let mut last_snapshot = start;
        for (i, item) in iter.enumerate() {
            if i % 512 == 0 && self.is_stale() {
                return;
            }
            let Ok(entry) = item else { continue };
            markers |= crate::folder_shortcut::marker(&entry.name);
            if entry.concealed(opts.show_hidden) {
                hidden_count += 1;
                continue;
            }
            entries.push(entry);

            // Cached contents already shown: skip partial snapshots (the list would shrink and grow
            // again) and wait for the full listing.
            if !showed_cache && last_snapshot.elapsed() >= SNAPSHOT_INTERVAL {
                last_snapshot = Instant::now();
                crate::collate::prepare(&entries[keyed..]);
                keyed = entries.len();
                let mut partial = entries.clone();
                let sort_start = Instant::now();
                opts.sort.sort(&mut partial);
                self.send(IoEvent::Listing {
                    generation,
                    path: path.clone(),
                    entries: Arc::new(partial),
                    sorted_by: opts.sort,
                    complete: false,
                    hidden_count,
                    timing: ListTiming {
                        enumerate: start.elapsed(),
                        sort: sort_start.elapsed(),
                        total: requested_at.elapsed(),
                    },
                    cached: false,
                });
            }
        }
        // A folder shortcut (#744) is opened at its target, not listed.
        if !shares && opts.follow_shortcut && self.answered_as_folder_shortcut(markers, &path) {
            return;
        }
        let enumerate = start.elapsed();
        let sort_start = Instant::now();
        crate::collate::prepare(&entries[keyed..]);
        opts.sort.sort(&mut entries);
        let sort = sort_start.elapsed();
        log::info!(
            "listed {} entries ({hidden_count} hidden): enumerate {:.1} ms, sort {:.1} ms, {}",
            entries.len(),
            enumerate.as_secs_f64() * 1e3,
            sort.as_secs_f64() * 1e3,
            path.display()
        );
        let entries = Arc::new(entries);
        if network {
            self.remember_network(&path, &entries, opts, hidden_count);
        }
        self.send(IoEvent::Listing {
            generation,
            path,
            entries,
            sorted_by: opts.sort,
            complete: true,
            hidden_count,
            timing: ListTiming {
                enumerate,
                sort,
                total: requested_at.elapsed(),
            },
            cached: false,
        });
    }

    #[cfg(test)]
    fn woke(&self) {
        self.wakeups.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(not(test))]
    #[expect(clippy::unused_self, reason = "only tests count wakeups")]
    const fn woke(&self) {}

    /// Watches `dir` through the hub (see `watch_hub`). Opening the OS watch can block on a
    /// network path, so this runs on a thread of its own, which ends once the watch is open.
    fn watch_dir(self, dir: &Path, show_hidden: bool) {
        let Some(hub) = watch_hub::hub() else {
            return;
        };
        let id = watch_hub::next_id();
        {
            // Checked under the lock, so a navigation either sees this watch or runs before the
            // check.
            let mut stop = self.watch_stop.lock();
            if self.is_stale() {
                return;
            }
            *stop = Some(id);
        }
        let fs = Arc::clone(&self.fs);
        let watched = watch_hub::Watched::new(self, dir.to_path_buf(), show_hidden);
        let _ = hub.send(watch_hub::Msg::Add(id, Box::new(watched)));
        let events = hub.clone();
        let opened = fs.watch_changes(
            dir,
            Box::new(move |event| {
                let _ = events.send(watch_hub::Msg::Event(id, event));
            }),
        );
        match opened {
            Ok(guard) => {
                let _ = hub.send(watch_hub::Msg::Armed(id, guard));
            }
            Err(err) => {
                log::warn!("cannot watch {}: {err}", dir.display());
                let _ = hub.send(watch_hub::Msg::Stop(id));
            }
        }
    }

    /// Network folder listed: remember it (shown first next time) and set up the recheck.
    fn remember_network(
        &self,
        path: &Path,
        entries: &Arc<Vec<Entry>>,
        opts: ListOptions,
        hidden_count: usize,
    ) {
        if opts.watch && entries.len() <= NET_RECHECK_MAX_ENTRIES {
            let (tx, rx) = flume::bounded(1);
            {
                // Under the lock: a navigation since then has already cleared the slot.
                let mut slot = self.recheck.lock();
                if self.is_stale() {
                    return;
                }
                *slot = Some(tx);
            }
            let job = self.clone();
            let dir = path.to_path_buf();
            let seen = Arc::clone(entries);
            let _ = std::thread::Builder::new()
                .name(format!("recheck-{}", self.generation))
                .spawn(move || job.recheck_dir(&dir, &seen, opts.show_hidden, &rx));
        }
        if entries.len() <= NET_CACHE_MAX_ENTRIES {
            self.cache.lock().put(
                path,
                Cached {
                    entries: Arc::clone(entries),
                    sorted_by: opts.sort,
                    show_hidden: opts.show_hidden,
                    rules: crate::entry::hidden_rules_version(),
                    hidden_count,
                },
            );
        }
    }

    /// Network folder recheck: on each signal, relist once and send only differences.
    /// Skipped while the server is unreachable (the view is not cleared).
    fn recheck_dir(
        self,
        dir: &Path,
        first: &[Entry],
        show_hidden: bool,
        wake: &flume::Receiver<()>,
    ) {
        type Fingerprint = (EntryKindKey, u64, Option<std::time::SystemTime>, u32);
        type EntryKindKey = u8;
        let fingerprint = |e: &Entry| -> Fingerprint {
            let kind = match e.kind {
                crate::entry::EntryKind::Dir => 0,
                crate::entry::EntryKind::File => 1,
                crate::entry::EntryKind::Link { .. } => 2,
            };
            (kind, e.size, e.modified, e.attributes)
        };
        let mut last: HashMap<Arc<str>, Fingerprint> = first
            .iter()
            .map(|e| (Arc::clone(&e.name), fingerprint(e)))
            .collect();
        loop {
            // Wait for a signal; leaving the folder drops the sender, which ends the wait.
            let signal = wake.recv();
            self.woke();
            if signal.is_err() || self.is_stale() {
                return;
            }
            let Ok(iter) = self.fs.read_dir(dir) else {
                continue;
            };
            let mut now: HashMap<Arc<str>, Fingerprint> = HashMap::with_capacity(last.len());
            let mut upserts = Vec::new();
            for entry in iter.filter_map(Result::ok) {
                if self.is_stale() {
                    return;
                }
                if entry.concealed(show_hidden) {
                    continue;
                }
                let fp = fingerprint(&entry);
                if last.get(&entry.name) != Some(&fp) {
                    upserts.push(entry.clone());
                }
                now.insert(entry.name, fp);
                if now.len() > NET_RECHECK_MAX_ENTRIES {
                    return;
                }
            }
            let removed: Vec<Arc<str>> = last
                .keys()
                .filter(|name| !now.contains_key(*name))
                .cloned()
                .collect();
            last = now;
            if upserts.is_empty() && removed.is_empty() {
                continue;
            }
            self.send(IoEvent::Delta {
                generation: self.generation,
                delta: Delta { upserts, removed },
            });
        }
    }

    /// Sends the delta for `changes` in `dir`, if there is one. Stats only the changes the
    /// notification didn't describe.
    fn send_delta(&self, dir: &Path, changes: Vec<Change>, show_hidden: bool) {
        let mut delta = Delta {
            upserts: Vec::new(),
            removed: Vec::new(),
        };
        for change in changes {
            match change {
                Change::Present(_, entry) if entry.concealed(show_hidden) => {
                    delta.removed.push(Arc::clone(&entry.name));
                }
                Change::Present(_, entry) => delta.upserts.push(entry),
                Change::Removed(path) => {
                    if let Some(name) = path.file_name() {
                        delta.removed.push(name.to_string_lossy().into());
                    }
                }
                Change::Unknown(path) => {
                    if let Some(name) = path.file_name() {
                        self.stat_into(&dir.join(name), show_hidden, &mut delta);
                    }
                }
            }
        }
        if !delta.is_empty() {
            self.send(IoEvent::Delta {
                generation: self.generation,
                delta,
            });
        }
    }

    /// Adds what `full` is now to `delta`: the entry, or its removal if gone or hidden.
    fn stat_into(&self, full: &Path, show_hidden: bool, delta: &mut Delta) {
        let name = full
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        match self.fs.stat(full) {
            Ok(entry) if !entry.concealed(show_hidden) => {
                // Found under another spelling (the case changed, or a short 8.3 name): the
                // item goes in under the name it has, and nothing stays under this one (#310).
                match self.fs.listed_name(full) {
                    Some(listed) => {
                        delta.upserts.push(entry.renamed(&listed));
                        delta.removed.push(name.into());
                    }
                    None => delta.upserts.push(entry),
                }
            }
            // Gone, or now hidden: remove from the list.
            _ => delta.removed.push(name.into()),
        }
    }
}

/// Localized message for an I/O error (common kinds get friendlier text).
pub(crate) fn describe_io_error(err: &std::io::Error) -> String {
    use std::io::ErrorKind;
    // An HRESULT (0x80070005) has no kind and no text of its own, only its number (#1069).
    if let Some(code) = err.raw_os_error()
        && crate::net::win32_code(code) != code
    {
        let plain = std::io::Error::from_raw_os_error(crate::net::win32_code(code));
        return describe_io_error(&plain);
    }
    match err.kind() {
        ErrorKind::NotFound => t!("io.not_found").into_owned(),
        ErrorKind::PermissionDenied => t!("io.denied").into_owned(),
        ErrorKind::NotADirectory => t!("io.not_dir").into_owned(),
        _ => err.to_string(),
    }
}

/// Re-sorts an existing snapshot (the UI calls this on a background executor).
pub fn resort(entries: &[Entry], spec: SortSpec) -> Vec<Entry> {
    let mut v = entries.to_vec();
    spec.sort(&mut v);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;
    use crate::fake::FakeFs;
    use crate::fs::RealFs;
    use crate::model::DirModel;

    type Events = Arc<Mutex<Vec<IoEvent>>>;

    fn service(fs: Arc<dyn Fs>) -> (DirService, Events) {
        let events: Events = Arc::default();
        let ev2 = Arc::clone(&events);
        let svc = DirService::new(fs, Arc::new(move |e| ev2.lock().push(e)));
        (svc, events)
    }

    fn opts(watch: bool) -> ListOptions {
        ListOptions {
            sort: SortSpec::default(),
            show_hidden: true,
            watch,
            follow_shortcut: true,
        }
    }

    fn wait_for(events: &Events, timeout: Duration, pred: impl Fn(&IoEvent) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if events.lock().iter().any(&pred) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn complete_listing_of(events: &Events, path: &Path) -> Option<usize> {
        events.lock().iter().find_map(|e| match e {
            IoEvent::Listing {
                path: p,
                complete: true,
                entries,
                ..
            } if p == path => Some(entries.len()),
            _ => None,
        })
    }

    /// Core guarantee: with the file system hung forever, navigate still returns immediately,
    /// later navigations get results, and the stale result is never sent after release.
    #[test]
    fn hung_directory_never_blocks_caller_or_later_navigation() {
        let fs = FakeFs::new();
        let hung = PathBuf::from(r"\\dead-server\share");
        let fast = PathBuf::from(r"C:\fast");
        fs.insert_many(&hung, 10);
        fs.insert_many(&fast, 3);
        fs.hang(&hung);
        let (svc, events) = service(Arc::clone(&fs) as Arc<dyn Fs>);

        let t = Instant::now();
        svc.navigate(hung.clone(), opts(true));
        let gen_fast = svc.navigate(fast.clone(), opts(true));
        assert!(
            t.elapsed() < Duration::from_millis(50),
            "navigate must not wait on I/O"
        );

        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { generation, complete: true, .. } if *generation == gen_fast
        )));
        assert_eq!(complete_listing_of(&events, &fast), Some(3));

        // Release the hung directory: the result is stale and must be dropped.
        fs.release(&hung);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(complete_listing_of(&events, &hung), None);
        assert!(
            !events
                .lock()
                .iter()
                .any(|e| matches!(e, IoEvent::ListFailed { .. })),
        );
    }

    /// Test probe: paths starting with `\\` are network locations; the test decides reachability.
    /// The shares answer is the share list or a Windows error code; so is the answer to
    /// reconnecting a mapped drive (`None`: nothing to reconnect), kept with the paths asked.
    struct FakeProbe(
        Mutex<crate::net::Reach>,
        Mutex<Result<Vec<crate::net::Share>, i32>>,
        Mutex<Reconnects>,
    );

    /// The answer to reconnecting a mapped drive, and the paths it was asked for.
    type Reconnects = (Option<Result<(), i32>>, Vec<PathBuf>);

    impl NetProbe for FakeProbe {
        fn unc(&self, path: &Path) -> Option<PathBuf> {
            path.to_string_lossy()
                .starts_with(r"\\")
                .then(|| path.to_path_buf())
        }
        fn reach(&self, _server: &str) -> crate::net::Reach {
            *self.0.lock()
        }
        fn shares(&self, _server: &str) -> std::io::Result<Vec<crate::net::Share>> {
            self.1
                .lock()
                .clone()
                .map_err(std::io::Error::from_raw_os_error)
        }
        fn reconnect(&self, path: &Path) -> Option<std::io::Result<()>> {
            let mut reconnect = self.2.lock();
            reconnect.1.push(path.to_path_buf());
            reconnect
                .0
                .map(|answer| answer.map_err(std::io::Error::from_raw_os_error))
        }
    }

    fn network_service(
        fs: Arc<dyn Fs>,
        reach: crate::net::Reach,
    ) -> (DirService, Events, Arc<FakeProbe>) {
        let probe = Arc::new(FakeProbe(
            Mutex::new(reach),
            Mutex::new(Ok(Vec::new())),
            Mutex::default(),
        ));
        let (svc, events) = service(fs);
        (
            svc.with_probe(Arc::clone(&probe) as Arc<dyn NetProbe>),
            events,
            probe,
        )
    }

    /// A mapped drive Windows remembers but hasn't connected (after a restart) is reconnected
    /// before listing; if that needs a sign-in, the "Sign in" button.
    #[test]
    fn an_unconnected_mapped_drive_is_reconnected_first() {
        let fs = FakeFs::new();
        let share = PathBuf::from(r"\\nas\team\reports");
        fs.insert_many(&share, 3);
        let (svc, events, probe) =
            network_service(Arc::clone(&fs) as Arc<dyn Fs>, crate::net::Reach::Up);
        probe.2.lock().0 = Some(Ok(()));
        let generation = svc.navigate(share.clone(), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { generation: g, complete: true, entries, .. }
                if *g == generation && entries.len() == 3
        )));
        assert_eq!(probe.2.lock().1, std::slice::from_ref(&share));

        probe.2.lock().0 = Some(Err(1326));
        let generation = svc.navigate(share, opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::ListFailed { generation: g, kind: FailKind::NeedsLogin, .. }
                if *g == generation
        )));
    }

    /// Unreachable server: don't wait for the hung listing (OS timeout is tens of seconds);
    /// fail right away and allow retry.
    #[test]
    fn unreachable_server_fails_fast() {
        let fs = FakeFs::new();
        let share = PathBuf::from(r"\\sleeping-nas\share");
        fs.insert_many(&share, 3);
        fs.hang(&share);
        let (svc, events, _) =
            network_service(Arc::clone(&fs) as Arc<dyn Fs>, crate::net::Reach::Down);
        let started = Instant::now();
        let generation = svc.navigate(share.clone(), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::ListFailed { generation: g, kind: FailKind::Offline, .. } if *g == generation
        )));
        assert!(started.elapsed() < Duration::from_secs(1));
        // The hung listing comes back later: failure was already reported, nothing more is sent.
        fs.release(&share);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(complete_listing_of(&events, &share), None);
    }

    /// A name the probe can't resolve doesn't fail the folder: Windows' redirector may still
    /// reach it (a NetBIOS-only name, or one in characters the probe mangled: #262).
    #[test]
    fn an_unresolved_name_waits_for_the_listing() {
        let fs = FakeFs::new();
        let share = PathBuf::from(r"\\文件服务器\共享文件夹");
        fs.insert_many(&share, 3);
        // The listing takes a while (connecting), so the probe answers first.
        fs.hang(&share);
        let (svc, events, _) = network_service(
            Arc::clone(&fs) as Arc<dyn Fs>,
            crate::net::Reach::NoSuchHost,
        );
        let generation = svc.navigate(share.clone(), opts(false));
        std::thread::sleep(Duration::from_millis(200));
        fs.release(&share);
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { generation: g, complete: true, entries, .. }
                if *g == generation && entries.len() == 3
        )));
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !events
                .lock()
                .iter()
                .any(|e| matches!(e, IoEvent::ListFailed { .. })),
            "not reported unreachable"
        );
    }

    /// Local folders are neither probed nor remembered.
    #[test]
    fn local_folders_are_not_probed() {
        let fs = FakeFs::new();
        let local = PathBuf::from(r"C:\local");
        fs.insert_many(&local, 2);
        let (svc, events, _) = network_service(fs, crate::net::Reach::Down);
        svc.navigate(local.clone(), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { complete: true, .. }
        )));
        assert_eq!(complete_listing_of(&events, &local), Some(2));
    }

    /// Visited network folders show their last contents first, even if the server hangs or is gone.
    #[test]
    fn network_folders_show_their_last_contents_first() {
        let fs = FakeFs::new();
        let share = PathBuf::from(r"\\nas\share\docs");
        fs.insert_many(&share, 4);
        let (svc, events, probe) =
            network_service(Arc::clone(&fs) as Arc<dyn Fs>, crate::net::Reach::Up);
        svc.navigate(share.clone(), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { complete: true, .. }
        )));
        // No cached contents the first time.
        assert!(
            !events
                .lock()
                .iter()
                .any(|e| matches!(e, IoEvent::Listing { cached: true, .. }))
        );

        // Revisit with the server hung: cached contents show up immediately.
        events.lock().clear();
        fs.hang(&share);
        let started = Instant::now();
        let generation = svc.navigate(share.clone(), opts(false));
        assert!(wait_for(&events, Duration::from_secs(1), |e| matches!(
            e,
            IoEvent::Listing { generation: g, cached: true, complete: false, entries, .. }
                if *g == generation && entries.len() == 4
        )));
        assert!(started.elapsed() < Duration::from_millis(500));

        // Server down: failure reported (cached contents stay on screen).
        *probe.0.lock() = crate::net::Reach::Down;
        let generation = svc.navigate(share, opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::ListFailed { generation: g, kind: FailKind::Offline, .. } if *g == generation
        )));
        assert!(events.lock().iter().any(|e| matches!(
            e,
            IoEvent::Listing { generation: g, cached: true, .. } if *g == generation
        )));
        fs.release_all();
    }

    /// No watch events for network folders and no polling: recheck (Arke regains focus) relists
    /// and sends both additions and removals.
    #[test]
    fn network_folders_are_rechecked_on_request() {
        let fs = FakeFs::new();
        let share = PathBuf::from(r"\\nas\share");
        fs.insert_dir(
            &share,
            vec![
                Entry::new("old.txt", crate::entry::EntryKind::File, 1, None, 0),
                Entry::new("keep.txt", crate::entry::EntryKind::File, 1, None, 0),
            ],
        );
        let (svc, events, _) =
            network_service(Arc::clone(&fs) as Arc<dyn Fs>, crate::net::Reach::Up);
        let generation = svc.navigate(share.clone(), opts(true));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { complete: true, .. }
        )));
        // No watch event, only the server-side contents changed.
        fs.remove(&share, "old.txt");
        fs.add_file(&share, "new.txt", 5);
        let calls = fs.read_dir_calls();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(fs.read_dir_calls(), calls, "no polling");
        svc.recheck();
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Delta { generation: g, delta }
                if *g == generation
                    && delta.upserts.iter().any(|u| &*u.name == "new.txt")
                    && delta.removed.iter().any(|r| &**r == "old.txt")
                    && !delta.upserts.iter().any(|u| &*u.name == "keep.txt")
        )));
        // After switching to a local folder the recheck no longer touches the network folder.
        svc.navigate(PathBuf::from(r"C:\elsewhere"), opts(false));
        std::thread::sleep(Duration::from_millis(300));
        let calls = fs.read_dir_calls();
        svc.recheck();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(fs.read_dir_calls(), calls);
    }

    /// Slow directories send partial snapshots instead of making the user wait for the full read.
    #[test]
    fn slow_directory_streams_partial_snapshots() {
        struct SlowIterFs(Arc<FakeFs>);
        impl Fs for SlowIterFs {
            fn read(&self, _: &Path, _: u64) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::Unsupported.into())
            }
            fn read_head(&self, _: &Path, _: u64) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::Unsupported.into())
            }

            fn read_dir(&self, path: &Path) -> std::io::Result<crate::fs::DirIter> {
                let inner = self.0.read_dir(path)?;
                Ok(Box::new(inner.inspect(|_| {
                    std::thread::sleep(Duration::from_millis(5));
                })))
            }
            fn stat(&self, path: &Path) -> std::io::Result<Entry> {
                self.0.stat(path)
            }
            fn watch(
                &self,
                path: &Path,
                cb: crate::fs::WatchCallback,
            ) -> std::io::Result<Box<dyn Send>> {
                self.0.watch(path, cb)
            }
        }
        let fake = FakeFs::new();
        let dir = PathBuf::from(r"\\slow\share");
        fake.insert_many(&dir, 100); // ~500ms
        let (svc, events) = service(Arc::new(SlowIterFs(fake)));
        svc.navigate(dir, opts(false));
        assert!(wait_for(&events, Duration::from_secs(3), |e| matches!(
            e,
            IoEvent::Listing { complete: false, entries, .. } if !entries.is_empty()
        )));
        assert!(wait_for(&events, Duration::from_secs(3), |e| matches!(
            e,
            IoEvent::Listing { complete: true, entries, .. } if entries.len() == 100
        )));
    }

    #[test]
    fn watch_events_become_deltas_and_stop_when_stale() {
        let fs = FakeFs::new();
        let dir = PathBuf::from(r"C:\w");
        fs.insert_many(&dir, 2);
        let (svc, events) = service(Arc::clone(&fs) as Arc<dyn Fs>);
        svc.navigate(dir.clone(), opts(true));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { complete: true, .. }
        )));
        let deadline = Instant::now() + Duration::from_secs(2);
        while fs.watcher_count(&dir) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }

        fs.add_file(&dir, "new.txt", 1);
        fs.remove(&dir, "file_000000.txt");
        fs.emit_changed(&dir, &["new.txt", "file_000000.txt"]);
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Delta { delta, .. }
                if delta.upserts.iter().any(|u| &*u.name == "new.txt")
                && delta.removed.iter().any(|r| &**r == "file_000000.txt")
        )));

        // After navigating away the watcher must stop (drop guard).
        svc.cancel();
        let deadline = Instant::now() + Duration::from_secs(2);
        while fs.watcher_count(&dir) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fs.watcher_count(&dir), 0);
    }

    /// A watched folder that doesn't change costs nothing: the watch thread sleeps until an event
    /// or until the folder is left, instead of checking every 100 ms (each background tab used to
    /// add these wakeups).
    #[test]
    fn idle_watch_does_not_poll_and_quits_when_left() {
        let fs = FakeFs::new();
        let dir = PathBuf::from(r"C:\idle");
        fs.insert_many(&dir, 3);
        let (svc, events) = service(Arc::clone(&fs) as Arc<dyn Fs>);
        svc.navigate(dir.clone(), opts(true));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { complete: true, .. }
        )));
        let deadline = Instant::now() + Duration::from_secs(2);
        while fs.watcher_count(&dir) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let before = svc.wakeups();
        std::thread::sleep(Duration::from_millis(1000));
        assert!(
            svc.wakeups() - before <= 1,
            "woke {} times in a second with nothing to do",
            svc.wakeups() - before
        );

        // Still reports changes right away.
        fs.add_file(&dir, "new.txt", 1);
        fs.emit_changed(&dir, &["new.txt"]);
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Delta { delta, .. } if delta.upserts.iter().any(|u| &*u.name == "new.txt")
        )));

        // Leaving the folder wakes the thread to quit (well before any polling interval).
        let left = Instant::now();
        svc.navigate(PathBuf::from(r"C:\elsewhere"), opts(false));
        while fs.watcher_count(&dir) > 0 {
            assert!(
                left.elapsed() < Duration::from_secs(2),
                "watch kept running after leaving"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A panic in background work fails only that listing; it must not crash the app or leave
    /// the UI loading forever.
    #[test]
    fn panic_in_listing_becomes_failure_event() {
        struct PanicFs;
        impl Fs for PanicFs {
            fn read(&self, _: &Path, _: u64) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::Unsupported.into())
            }
            fn read_head(&self, _: &Path, _: u64) -> std::io::Result<Vec<u8>> {
                Err(std::io::ErrorKind::Unsupported.into())
            }

            fn read_dir(&self, _: &Path) -> std::io::Result<crate::fs::DirIter> {
                Ok(Box::new(std::iter::once_with(
                    || -> std::io::Result<Entry> { panic!("simulated background bug") },
                )))
            }
            fn stat(&self, _: &Path) -> std::io::Result<Entry> {
                Err(std::io::ErrorKind::NotFound.into())
            }
            fn watch(
                &self,
                _: &Path,
                _: crate::fs::WatchCallback,
            ) -> std::io::Result<Box<dyn Send>> {
                Err(std::io::ErrorKind::Unsupported.into())
            }
        }
        let (svc, events) = service(Arc::new(PanicFs));
        svc.navigate(PathBuf::from(r"C:\x"), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::ListFailed { .. }
        )));
    }

    #[test]
    fn missing_dir_reports_failure() {
        let (svc, events) = service(FakeFs::new());
        svc.navigate(PathBuf::from(r"C:\nope"), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::ListFailed { .. }
        )));
    }

    /// A path to a file (typed in full, from the command line) is reported as a file, not as a
    /// listing failure; a missing path still fails.
    #[test]
    fn file_paths_are_reported_as_files() {
        let fs = FakeFs::new();
        let dir = PathBuf::from(r"\\nas\team\報告\Monthly\202611");
        fs.insert_dir(
            &dir,
            vec![Entry::new(
                "Quarterly Review — 11月專案.docx",
                crate::entry::EntryKind::File,
                10,
                None,
                0,
            )],
        );
        let file = dir.join("Quarterly Review — 11月專案.docx");
        let (svc, events, _) = network_service(fs, crate::net::Reach::Up);
        let generation = svc.navigate(file.clone(), opts(true));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::IsFile { generation: g, path } if *g == generation && *path == file
        )));
        assert!(
            !events
                .lock()
                .iter()
                .any(|e| matches!(e, IoEvent::ListFailed { .. }))
        );

        let missing = dir.join("gone.docx");
        let generation = svc.navigate(missing, opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::ListFailed { generation: g, .. } if *g == generation
        )));
    }

    /// `\\server` lists the server's disk shares as folders; `$` shares count as hidden.
    #[test]
    fn servers_list_their_shares() {
        use crate::net::{STYPE_DISKTREE, Share};
        let fs = FakeFs::new();
        let (svc, events, probe) =
            network_service(Arc::clone(&fs) as Arc<dyn Fs>, crate::net::Reach::Up);
        *probe.1.lock() = Ok(vec![
            Share {
                name: "team".into(),
                kind: STYPE_DISKTREE,
            },
            Share {
                name: "C$".into(),
                kind: STYPE_DISKTREE | 0x8000_0000,
            },
            Share {
                name: "IPC$".into(),
                kind: 3 | 0x8000_0000,
            },
        ]);
        let server = PathBuf::from(r"\\nas");
        let hidden_off = ListOptions {
            show_hidden: false,
            ..opts(true)
        };
        let generation = svc.navigate(server.clone(), hidden_off);
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { generation: g, complete: true, entries, hidden_count: 1, .. }
                if *g == generation && entries.len() == 1 && &*entries[0].name == "team"
                    && entries[0].is_dir_like()
        )));
        assert_eq!(fs.watcher_count(&server), 0, "a share list isn't watched");

        let generation = svc.navigate(server.clone(), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { generation: g, complete: true, entries, .. }
                if *g == generation && entries.len() == 2
        )));

        // Not signed in: the "Sign in" button.
        *probe.1.lock() = Err(5);
        let generation = svc.navigate(server, opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::ListFailed { generation: g, kind: FailKind::NeedsLogin, .. }
                if *g == generation
        )));
    }

    /// An unreachable server fails fast while its share list hangs.
    #[test]
    fn unreachable_server_share_list_fails_fast() {
        struct HungProbe;
        impl NetProbe for HungProbe {
            fn unc(&self, path: &Path) -> Option<PathBuf> {
                Some(path.to_path_buf())
            }
            fn reach(&self, _server: &str) -> crate::net::Reach {
                crate::net::Reach::Down
            }
            fn shares(&self, _server: &str) -> std::io::Result<Vec<crate::net::Share>> {
                std::thread::sleep(Duration::from_secs(3));
                Ok(Vec::new())
            }
        }
        let (svc, events) = service(FakeFs::new());
        let svc = svc.with_probe(Arc::new(HungProbe));
        let started = Instant::now();
        let generation = svc.navigate(PathBuf::from(r"\\sleeping-nas"), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::ListFailed { generation: g, kind: FailKind::Offline, .. } if *g == generation
        )));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    #[should_panic(expected = "file system call on the UI thread")]
    fn fake_fs_panics_on_ui_thread() {
        crate::fs::mark_ui_thread();
        let fs = FakeFs::new();
        let _ = fs.read_dir(Path::new(r"C:\"));
    }

    /// The list shown after everything received so far: the complete listing, then each delta.
    fn shown(events: &Events) -> Vec<String> {
        let mut model = DirModel::new(PathBuf::new(), 1, SortSpec::default());
        for e in events.lock().iter() {
            match e {
                IoEvent::Listing {
                    complete: true,
                    entries,
                    ..
                } => {
                    model.set_snapshot(Arc::clone(entries), SortSpec::default(), true);
                }
                IoEvent::Delta { delta, .. } => {
                    model.apply_delta(delta.clone());
                }
                _ => {}
            }
        }
        model.entries.iter().map(|e| e.name.to_string()).collect()
    }

    /// Waits until the list shown is `want`; whether it got there.
    fn shows(events: &Events, want: &[&str]) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if shown(events) == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// #310: renamed to change only the case. Windows still finds the old spelling, so the item
    /// must go in under the name it has now, and the old spelling must leave the list.
    #[test]
    fn a_rename_that_only_changes_case_leaves_one_item() {
        let fs = FakeFs::new();
        let dir = PathBuf::from(r"C:\w");
        fs.insert_dir(
            &dir,
            vec![Entry::new("report.txt", EntryKind::File, 1, None, 0)],
        );
        let (svc, events) = service(Arc::clone(&fs) as Arc<dyn Fs>);
        svc.navigate(dir.clone(), opts(true));
        assert!(shows(&events, &["report.txt"]));
        let deadline = Instant::now() + Duration::from_secs(2);
        while fs.watcher_count(&dir) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        fs.remove(&dir, "report.txt");
        fs.add_file(&dir, "Report.txt", 1);
        // Only the old spelling is reported: the item is found under it all the same.
        fs.emit_changed(&dir, &["report.txt"]);
        assert!(
            shows(&events, &["Report.txt"]),
            "shown: {:?}",
            shown(&events)
        );
        svc.cancel();
    }

    /// The same on the real file system, in the temp directory.
    #[test]
    fn real_fs_case_only_rename_leaves_one_item() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        std::fs::write(dir.join("report.txt"), b"x").unwrap();
        let (svc, events) = service(Arc::new(RealFs));
        svc.navigate(dir.clone(), opts(true));
        assert!(shows(&events, &["report.txt"]));
        std::thread::sleep(Duration::from_millis(300));
        std::fs::rename(dir.join("report.txt"), dir.join("Report.txt")).unwrap();
        assert!(
            shows(&events, &["Report.txt"]),
            "shown: {:?}",
            shown(&events)
        );
        svc.cancel();
    }

    /// Real file system: only touches the temp directory.
    #[test]
    fn real_fs_lists_and_watches_temp_dir() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        for i in 0..20 {
            std::fs::write(dir.join(format!("f{i}.txt")), b"x").unwrap();
        }
        std::fs::create_dir(dir.join("sub")).unwrap();

        let (svc, events) = service(Arc::new(RealFs));
        svc.navigate(dir.clone(), opts(true));
        assert!(wait_for(&events, Duration::from_secs(5), |e| matches!(
            e,
            IoEvent::Listing { complete: true, entries, .. }
                if entries.len() == 21 && entries[0].name.as_ref() == "sub"
        )));
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(dir.join("new.txt"), b"y").unwrap();
        assert!(wait_for(&events, Duration::from_secs(5), |e| matches!(
            e,
            IoEvent::Delta { delta, .. } if delta.upserts.iter().any(|u| &*u.name == "new.txt")
        )));
        svc.cancel();
    }

    /// A file system whose watch describes changes (as NTFS's extended records do): the test
    /// sends them, and counts the stats.
    struct Describing {
        inner: Arc<FakeFs>,
        stats: std::sync::atomic::AtomicUsize,
        on_change: Mutex<Option<Arc<crate::fs::ChangeCallback>>>,
    }

    impl Fs for Describing {
        fn read_dir(&self, path: &Path) -> std::io::Result<crate::fs::DirIter> {
            self.inner.read_dir(path)
        }
        fn stat(&self, path: &Path) -> std::io::Result<Entry> {
            self.stats.fetch_add(1, Ordering::SeqCst);
            self.inner.stat(path)
        }
        fn watch(
            &self,
            path: &Path,
            cb: crate::fs::WatchCallback,
        ) -> std::io::Result<Box<dyn Send>> {
            self.inner.watch(path, cb)
        }
        fn watch_changes(
            &self,
            _: &Path,
            on_change: crate::fs::ChangeCallback,
        ) -> std::io::Result<Box<dyn Send>> {
            let on_change = Arc::new(on_change);
            *self.on_change.lock() = Some(Arc::clone(&on_change));
            Ok(Box::new(on_change))
        }
        fn read(&self, _: &Path, _: u64) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
        fn read_head(&self, _: &Path, _: u64) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    impl Describing {
        /// Waits until the folder is watched, then sends `changes`.
        fn send(&self, changes: Vec<Change>) {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let watching = self.on_change.lock().clone();
                if let Some(on_change) = watching {
                    on_change(crate::fs::ChangeEvent::Changed(changes));
                    return;
                }
                assert!(Instant::now() < deadline, "never watched");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Changes the notification described (a new file with its size, a deleted one, a file now
    /// hidden) become a delta without any stat; the last change of a name is the one that counts;
    /// a change it didn't describe is stat'ed as before.
    #[test]
    fn described_changes_need_no_stat() {
        const HIDDEN: u32 = 0x2;
        let fake = FakeFs::new();
        let dir = PathBuf::from(r"C:\w");
        fake.insert_many(&dir, 3);
        let fs = Arc::new(Describing {
            inner: Arc::clone(&fake),
            stats: std::sync::atomic::AtomicUsize::new(0),
            on_change: Mutex::new(None),
        });
        let (svc, events) = service(Arc::clone(&fs) as Arc<dyn Fs>);
        let hidden_off = ListOptions {
            show_hidden: false,
            ..opts(true)
        };
        svc.navigate(dir.clone(), hidden_off);
        assert!(shows(
            &events,
            &["file_000000.txt", "file_000001.txt", "file_000002.txt"]
        ));
        let file = |name: &str, size: u64, attributes: u32| {
            Change::Present(
                dir.join(name),
                Entry::new(name, EntryKind::File, size, None, attributes),
            )
        };
        fs.send(vec![
            file("new.txt", 7, 0x20),
            Change::Removed(dir.join("file_000000.txt")),
            file("file_000001.txt", 1, HIDDEN),
            file("gone.txt", 1, 0x20),
            Change::Removed(dir.join("gone.txt")),
            Change::Removed(dir.join("back.txt")),
            file("back.txt", 4, 0x20),
        ]);
        assert!(
            shows(&events, &["back.txt", "file_000002.txt", "new.txt"]),
            "shown: {:?}",
            shown(&events)
        );
        assert!(events.lock().iter().any(|e| matches!(
            e,
            IoEvent::Delta { delta, .. }
                if delta.upserts.iter().any(|u| &*u.name == "new.txt" && u.size == 7)
        )));
        assert_eq!(fs.stats.load(Ordering::SeqCst), 0, "nothing was stat'ed");

        // Not described: looked up.
        fake.remove(&dir, "file_000002.txt");
        fs.send(vec![Change::Unknown(dir.join("file_000002.txt"))]);
        assert!(
            shows(&events, &["back.txt", "new.txt"]),
            "shown: {:?}",
            shown(&events)
        );
        assert_eq!(fs.stats.load(Ordering::SeqCst), 1);
        svc.cancel();
    }

    /// Many folders watched at once (tabs, panes, the tree) each get their own deltas from the
    /// shared watch thread, and leaving one stops only its watch.
    #[test]
    fn many_watched_folders_share_the_watch_thread() {
        let fs = FakeFs::new();
        let dirs: Vec<PathBuf> = (0..8)
            .map(|i| PathBuf::from(format!(r"C:\tab{i}")))
            .collect();
        let services: Vec<(DirService, Events)> = dirs
            .iter()
            .map(|dir| {
                fs.insert_many(dir, 1);
                let (svc, events) = service(Arc::clone(&fs) as Arc<dyn Fs>);
                svc.navigate(dir.clone(), opts(true));
                (svc, events)
            })
            .collect();
        for (dir, (_, events)) in dirs.iter().zip(&services) {
            assert!(shows(events, &["file_000000.txt"]));
            let deadline = Instant::now() + Duration::from_secs(2);
            while fs.watcher_count(dir) == 0 {
                assert!(Instant::now() < deadline, "{} never watched", dir.display());
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        for (i, dir) in dirs.iter().enumerate() {
            let name = format!("only-in-{i}.txt");
            fs.add_file(dir, &name, 1);
            fs.emit_changed(dir, &[name.as_str()]);
        }
        for (i, (_, events)) in services.iter().enumerate() {
            let name = format!("only-in-{i}.txt");
            assert!(
                shows(events, &["file_000000.txt", name.as_str()]),
                "tab {i}: {:?}",
                shown(events)
            );
        }
        services[3].0.cancel();
        let deadline = Instant::now() + Duration::from_secs(2);
        while fs.watcher_count(&dirs[3]) > 0 {
            assert!(
                Instant::now() < deadline,
                "the left folder is still watched"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        for (i, dir) in dirs.iter().enumerate() {
            assert_eq!(
                fs.watcher_count(dir),
                usize::from(i != 3),
                "{}",
                dir.display()
            );
        }
    }

    #[test]
    fn folder_shortcut_emits_folder_shortcut_instead_of_listing() {
        let fs = FakeFs::new();
        let dir = PathBuf::from(r"C:\NetHood\share");
        let hidden_system = 0x02 | 0x04;
        fs.insert_dir(
            &dir,
            vec![
                Entry::new(
                    "desktop.ini",
                    crate::entry::EntryKind::File,
                    64,
                    None,
                    hidden_system,
                ),
                Entry::new("target.lnk", crate::entry::EntryKind::File, 128, None, 0),
            ],
        );
        fs.set_content(
            dir.join("desktop.ini"),
            b"[.ShellClassInfo]\r\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}\r\nFlags=2\r\n"
                .to_vec(),
        );
        let (svc, events) = service(Arc::clone(&fs) as Arc<dyn Fs>);
        let generation = svc.navigate(dir.clone(), opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::FolderShortcut { generation: g, path } if *g == generation && *path == dir
        )));
        assert!(!events.lock().iter().any(|e| matches!(
            e,
            IoEvent::Listing { generation: g, .. } if *g == generation
        )));
    }

    #[test]
    fn folder_without_clsid2_lists_normally() {
        let fs = FakeFs::new();
        let dir = PathBuf::from(r"C:\NormalFolder");
        fs.insert_dir(
            &dir,
            vec![
                Entry::new("desktop.ini", crate::entry::EntryKind::File, 32, None, 0x02),
                Entry::new("target.lnk", crate::entry::EntryKind::File, 128, None, 0),
            ],
        );
        fs.set_content(
            dir.join("desktop.ini"),
            b"[.ShellClassInfo]\r\nLocalizedResourceName=Custom\r\n".to_vec(),
        );
        let (svc, events) = service(Arc::clone(&fs) as Arc<dyn Fs>);
        let generation = svc.navigate(dir, opts(false));
        assert!(wait_for(&events, Duration::from_secs(2), |e| matches!(
            e,
            IoEvent::Listing { generation: g, complete: true, .. } if *g == generation
        )));
    }
}
