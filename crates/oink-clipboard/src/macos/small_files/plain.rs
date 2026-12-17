//! Whole selections received as ordinary files, for a Mac whose File Provider
//! extension cannot be used (a package without an Apple team has none).
//!
//! - Nothing is fetched while an offer is only announced or hovered. A real drop
//!   or paste starts one worker, which copies every root with its subtree into
//!   the clipboard file cache. Readers wait for the complete batch.
//! - A batch shares the cache's layout, locks and 24 h retention. One whose
//!   roots were all handed to a drop target is removed with its last reader.
//! - There is no on-demand hydration here: a consumer gets a path or a stream
//!   only after the bytes are on disk.
use super::*;
use crate::model::{DirectoryCursor, DirectoryPage, MAX_DISCOVERED_NODES, NodeKind};
use std::collections::HashSet;
use std::sync::atomic::AtomicU64;

/// Read size of one source request. Cancellation is checked between requests.
const BLOCK: usize = 1024 * 1024;

struct Entry {
    node: FileNode,
    /// Relative to the batch's `files` directory.
    path: PathBuf,
    children: Vec<NodeId>,
}

/// A complete batch on disk. The shared lock keeps cache cleanup away while a
/// receiver or one of its readers is alive.
struct Tree {
    cache: PathBuf,
    batch: PathBuf,
    nodes: HashMap<NodeId, Entry>,
    roots: Vec<NodeId>,
    stored: Vec<StoredFile>,
    consumed: Mutex<HashSet<NodeId>>,
    lease: Option<File>,
}
impl Tree {
    fn path(&self, node: NodeId) -> io::Result<PathBuf> {
        let entry = self
            .nodes
            .get(&node)
            .ok_or_else(|| content::unavailable(Unavailable::NoSuchItem))?;
        Ok(self.batch.join("files").join(&entry.path))
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let consumed = self.consumed.lock().unwrap_or_else(|e| e.into_inner());
        let delivered = self.roots.iter().all(|root| consumed.contains(root));
        drop(consumed);
        drop(self.lease.take());
        // Every root reached its drop target, so this copy has no reader left.
        // The exclusive lock fails while another process still reads the batch.
        if delivered && let Ok(Some(_lock)) = lock_at(&self.batch, false) {
            let _ = remove_directory(&self.batch);
            crate::cache::changed(&self.cache);
        }
    }
}

struct Partial {
    path: PathBuf,
    destination: PathBuf,
    nodes: HashMap<NodeId, Entry>,
    roots: Vec<NodeId>,
    stored: Vec<StoredFile>,
    lock: Option<File>,
}
impl Partial {
    fn commit(mut self, cache: &Path) -> io::Result<Tree> {
        fs::rename(&self.path, &self.destination)?;
        let lock = self.lock.take().ok_or(io::ErrorKind::InvalidData)?;
        // SAFETY: the owned descriptor stays open for the lifetime of the tree.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        crate::cache::changed(cache);
        Ok(Tree {
            cache: cache.into(),
            batch: self.destination.clone(),
            nodes: std::mem::take(&mut self.nodes),
            roots: std::mem::take(&mut self.roots),
            stored: std::mem::take(&mut self.stored),
            consumed: Mutex::default(),
            lease: Some(lock),
        })
    }
}
impl Drop for Partial {
    fn drop(&mut self) {
        // After a commit the partial path no longer exists.
        let _ = fs::remove_dir_all(&self.path);
    }
}

enum Phase {
    Idle,
    Running,
    Ready(Arc<Tree>),
    Failed(Unavailable),
}

pub struct PlainFiles {
    owner: Weak<PlainFiles>,
    cache: PathBuf,
    files: Arc<dyn Namespace>,
    roots: Vec<FileNode>,
    guard: ReaderGuard,
    phase: Mutex<Phase>,
    changed: Condvar,
    cancelled: AtomicBool,
    bytes: AtomicU64,
    done: AtomicU64,
    publication: Mutex<Option<ClipboardIdentity>>,
}
impl std::fmt::Debug for PlainFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlainFiles").field("roots", &self.roots.len()).finish()
    }
}
impl PlainFiles {
    /// Bind a receiver to a remote drag before its native session starts. It
    /// stays idle until the drop is accepted and the source grants delivery.
    pub fn for_drag(spec: &NativeSpec) -> io::Result<Arc<Self>> {
        // The first live receiver of a namespace serves its native reads. One
        // left by a File Provider activation that failed would be asked in
        // place of this one, so such a drag is not promised. Files that need
        // no received copy report a lease as well and have nothing to receive.
        let served = spec
            .file_contents
            .as_ref()
            .and_then(|files| files.namespace())
            .is_some_and(|files| files.native_lease().is_ok());
        if served {
            return Err(content::unavailable(Unavailable::Unsupported));
        }
        Self::bound(spec, Arc::new(|| Ok(())))
    }
    /// The clipboard counterpart. `None` leaves the offer to the File Provider.
    pub(in crate::macos) fn for_clipboard(spec: &NativeSpec, current: ReaderGuard) -> io::Result<Option<Arc<Self>>> {
        let provider = crate::macos::file_provider::publication_reason();
        if !crate::macos::file_provider::unusable(provider) || ROOT.get().is_none() {
            return Ok(None);
        }
        if spec
            .file_contents
            .as_ref()
            .and_then(|files| files.namespace())
            .is_none()
        {
            return Ok(None);
        }
        current()?;
        Self::bound(spec, current).map(Some)
    }
    fn bound(spec: &NativeSpec, guard: ReaderGuard) -> io::Result<Arc<Self>> {
        let files = spec
            .file_contents
            .as_ref()
            .and_then(|files| files.namespace())
            .ok_or_else(|| content::unavailable(Unavailable::Unsupported))?;
        let cache = ROOT
            .get()
            .cloned()
            .ok_or_else(|| content::unavailable(Unavailable::ReadFailed))?;
        let roots = files.roots();
        if roots.is_empty() {
            return Err(content::unavailable(Unavailable::NoSuchItem));
        }
        let this = Self::new(cache, files.clone(), roots, guard);
        let native: Arc<dyn NativeFiles> = this.clone();
        files.bind_native(Arc::downgrade(&native))?;
        Ok(this)
    }
    fn new(cache: PathBuf, files: Arc<dyn Namespace>, roots: Vec<FileNode>, guard: ReaderGuard) -> Arc<Self> {
        Arc::new_cyclic(|owner| Self {
            owner: owner.clone(),
            cache,
            files,
            roots,
            guard,
            phase: Mutex::new(Phase::Idle),
            changed: Condvar::new(),
            cancelled: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            done: AtomicU64::new(0),
            publication: Mutex::new(None),
        })
    }

    /// A receiver over `files` whose batches go to `cache`, already bound.
    #[cfg(all(test, debug_assertions))]
    fn bound_in(cache: &Path, files: Arc<dyn Namespace>) -> Arc<Self> {
        let this = Self::new(cache.into(), files.clone(), files.roots(), Arc::new(|| Ok(())));
        let native: Arc<dyn NativeFiles> = this.clone();
        files.bind_native(Arc::downgrade(&native)).unwrap();
        this
    }

    /// Give up a receiver whose drag ended without a drop or whose clipboard
    /// offer was replaced. A complete batch is left to the cache's retention.
    pub fn cancel(&self) {
        let mut phase = self.phase.lock().unwrap();
        let running = match *phase {
            Phase::Ready(_) | Phase::Failed(_) => return,
            Phase::Running => true,
            Phase::Idle => false,
        };
        *phase = Phase::Failed(Unavailable::Cancelled);
        self.cancelled.store(true, Ordering::Release);
        self.changed.notify_all();
        drop(phase);
        if running {
            self.files.cancel_native_delivery();
        }
    }

    fn start(self: &Arc<Self>) {
        let mut phase = self.phase.lock().unwrap();
        if !matches!(*phase, Phase::Idle) {
            return;
        }
        *phase = Phase::Running;
        let this = self.clone();
        let spawned = std::thread::Builder::new()
            .name("oink-plain-files".into())
            .spawn(move || {
                let result = this.receive();
                let mut phase = this.phase.lock().unwrap();
                if !matches!(*phase, Phase::Running) {
                    return; // Cancelled meanwhile: dropping the partial batch removes it.
                }
                let result = result.and_then(|partial| {
                    this.check()?;
                    partial.commit(&this.cache)
                });
                *phase = match result {
                    Ok(tree) => Phase::Ready(Arc::new(tree)),
                    Err(error) => {
                        let reason = content::reason(&error);
                        tracing::warn!(?reason, code = ?error.raw_os_error(), "receiving plain files failed");
                        Phase::Failed(reason)
                    }
                };
                this.changed.notify_all();
            });
        if let Err(error) = spawned {
            *phase = Phase::Failed(content::reason(&error));
            self.changed.notify_all();
        }
    }

    /// Block until the whole batch is on disk. The worker's own source reads
    /// carry the no-progress bound; `current` lets the caller leave earlier.
    fn wait(&self, current: &dyn Fn() -> io::Result<()>) -> io::Result<Arc<Tree>> {
        let mut phase = self.phase.lock().unwrap();
        loop {
            match &*phase {
                Phase::Ready(tree) => return Ok(tree.clone()),
                Phase::Failed(reason) => return Err(content::unavailable(*reason)),
                Phase::Idle | Phase::Running => {}
            }
            current()?;
            phase = self.changed.wait_timeout(phase, Duration::from_millis(50)).unwrap().0;
        }
    }
    fn ready(&self) -> Option<Arc<Tree>> {
        match &*self.phase.lock().unwrap() {
            Phase::Ready(tree) => Some(tree.clone()),
            _ => None,
        }
    }
    fn demanded(&self) -> io::Result<Arc<Tree>> {
        self.owner
            .upgrade()
            .ok_or_else(|| content::unavailable(Unavailable::Cancelled))?
            .start();
        self.wait(&|| Ok(()))
    }

    fn check(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(content::unavailable(Unavailable::Cancelled));
        }
        (self.guard)()
    }

    fn published(&self, name: Option<&str>, count: u64) {
        let identity = crate::macos::clipboard_key::current(name)
            .ok()
            .filter(|_| crate::macos::pasteboard::change_count(name) == count)
            .map(|key| ClipboardIdentity {
                name: name.map(str::to_owned),
                key,
            });
        *self.publication.lock().unwrap() = identity;
    }

    fn receive(&self) -> io::Result<Partial> {
        self.check()?;
        self.files.start_native_delivery();
        self.files.prepare_while(&|| self.check().is_ok())?;
        self.check()?;
        // Promise roots get their names during preparation, so read them now.
        let roots = self.files.roots();
        if roots.is_empty() {
            return Err(content::unavailable(Unavailable::NoSuchItem));
        }
        private_dir(&self.cache)?;
        let lock = loop {
            if let Some(lock) = lock_root(&self.cache)? {
                break lock;
            }
            self.check()?;
            std::thread::sleep(Duration::from_millis(5));
        };
        let (path, destination) = loop {
            let id = crate::store::BatchId::random()?.name();
            let path = self.cache.join(format!("{id}.partial"));
            let destination = self.cache.join(format!("{id}.ready"));
            if destination.try_exists()? {
                continue;
            }
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => break (path, destination),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let batch_lock = lock_root(&path)?.ok_or_else(|| content::unavailable(Unavailable::ReadFailed))?;
        let mut partial = Partial {
            path,
            destination,
            nodes: HashMap::new(),
            roots: Vec::new(),
            stored: Vec::new(),
            lock: Some(batch_lock),
        };
        // As in the small-file cache: a slow source must not hold the admission lock.
        drop(lock);
        private_dir(&partial.path.join("files"))?;
        let mut buffer = vec![0u8; BLOCK];
        for root in &roots {
            if root.parent.is_some() {
                return Err(content::unavailable(Unavailable::InvalidData));
            }
            self.node(&mut partial, root, Path::new(""), 0, &mut buffer)?;
            partial.roots.push(root.id);
        }
        let record = Record {
            created_ms: received::now(),
            clipboard: self.publication.lock().unwrap().clone(),
            bytes: self.bytes.load(Ordering::Acquire),
        };
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(partial.path.join(RECORD))?;
        writer.write_all(&serde_json::to_vec(&record)?)?;
        writer.sync_all()?;
        self.check()?;
        Ok(partial)
    }

    /// Create `node` in `parent` under a name that is free on disk. APFS decides
    /// what collides, including case and Unicode normalization.
    fn create<T>(
        &self,
        parent: &Path,
        node: &FileNode,
        mut make: impl FnMut(&Path) -> io::Result<T>,
    ) -> io::Result<(PathBuf, T)> {
        let target = crate::sync::files::TargetOs::current();
        let base = crate::sync::files::sanitize_component(&node.name, target);
        let mut name = base.clone();
        for suffix in 2..=10_000 {
            match make(&parent.join(&name)) {
                Ok(made) => return Ok((PathBuf::from(name), made)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    self.check()?;
                    name = crate::sync::files::names::with_suffix(&base, suffix, target);
                }
                Err(error) => return Err(error),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn node(
        &self,
        partial: &mut Partial,
        node: &FileNode,
        parent: &Path,
        depth: usize,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        self.check()?;
        if depth > 256 || !node.valid() || partial.nodes.len() >= MAX_DISCOVERED_NODES {
            return Err(content::unavailable(Unavailable::LimitExceeded));
        }
        if partial.nodes.contains_key(&node.id) {
            return Err(content::unavailable(Unavailable::InvalidData));
        }
        let directory = partial.path.join("files").join(parent);
        if let Some(target) = node.kind.symlink_target() {
            if !oink_foundation::content::safe_symlink_target(target, depth) {
                return Err(content::unavailable(Unavailable::InvalidData));
            }
            // The link itself is received. Its target is never opened.
            let (name, ()) = self.create(&directory, node, |path| std::os::unix::fs::symlink(target, path))?;
            partial.nodes.insert(
                node.id,
                Entry {
                    node: node.clone(),
                    path: parent.join(name),
                    children: Vec::new(),
                },
            );
            return Ok(());
        }
        if node.kind == NodeKind::Directory {
            let (name, ()) = self.create(&directory, node, |path| fs::DirBuilder::new().mode(0o755).create(path))?;
            let path = parent.join(name);
            let mut children = Vec::new();
            let mut cursor: Option<DirectoryCursor> = None;
            loop {
                self.check()?;
                let page = self.files.list(node.id, cursor)?;
                page.validate(cursor).map_err(content::unavailable)?;
                children.extend(page.entries);
                if partial.nodes.len() + children.len() > MAX_DISCOVERED_NODES {
                    return Err(content::unavailable(Unavailable::LimitExceeded));
                }
                cursor = page.next;
                if cursor.is_none() {
                    break;
                }
            }
            partial.nodes.insert(
                node.id,
                Entry {
                    node: node.clone(),
                    path: path.clone(),
                    children: children.iter().map(|child| child.id).collect(),
                },
            );
            for child in &children {
                self.node(partial, child, &path, depth + 1, buffer)?;
            }
            return Ok(());
        }
        let selected = self.files.select(node.id)?;
        if selected.id != node.id || selected.kind != NodeKind::File {
            return Err(content::unavailable(Unavailable::Superseded));
        }
        let (name, mut writer) = self.create(&directory, node, |path| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(path)
        })?;
        let mut reader = content::terminal_reader(self.files.open(selected.id, selected.version, 0)?);
        let mut copied = 0u64;
        loop {
            self.check()?;
            let count = reader.read(buffer)?;
            if count == 0 {
                break;
            }
            copied = copied
                .checked_add(count as u64)
                .ok_or_else(|| content::unavailable(Unavailable::LimitExceeded))?;
            if matches!(selected.size, ContentSize::Known(size) if copied > size) {
                return Err(content::unavailable(Unavailable::Superseded));
            }
            writer.write_all(&buffer[..count])?;
            self.bytes.fetch_add(count as u64, Ordering::AcqRel);
        }
        if matches!(selected.size, ContentSize::Known(size) if copied != size) {
            return Err(content::unavailable(Unavailable::ReadFailed));
        }
        if let Some(ms) = selected.modified_ms {
            let time = if ms >= 0 {
                UNIX_EPOCH.checked_add(Duration::from_millis(ms as u64))
            } else {
                UNIX_EPOCH.checked_sub(Duration::from_millis(ms.unsigned_abs()))
            };
            writer.set_modified(time.ok_or_else(|| content::unavailable(Unavailable::InvalidData))?)?;
        }
        received::apply_exec_bits(&writer, selected.exec_bits)?;
        self.done.fetch_add(1, Ordering::AcqRel);
        partial.stored.push(StoredFile {
            node: node.id,
            version: selected.version,
            size: copied,
        });
        partial.nodes.insert(
            node.id,
            Entry {
                node: FileNode {
                    size: ContentSize::Known(copied),
                    version: selected.version,
                    modified_ms: selected.modified_ms,
                    exec_bits: selected.exec_bits,
                    ..node.clone()
                },
                path: parent.join(name),
                children: Vec::new(),
            },
        );
        Ok(())
    }
}

impl NativeFiles for PlainFiles {
    fn consumed(&self, nodes: &[NodeId]) -> io::Result<()> {
        if let Some(tree) = self.ready() {
            tree.consumed.lock().unwrap().extend(nodes.iter().copied());
        }
        Ok(())
    }
    fn lease(&self) -> io::Result<content::namespace::NativeLease> {
        // A promise can be asked for after the drag ended. Its lease keeps this
        // receiver, and with it the batch on disk, until the promise is gone.
        let owner = self
            .owner
            .upgrade()
            .ok_or_else(|| content::unavailable(Unavailable::Cancelled))?;
        Ok(Box::new(owner))
    }
    fn persist_link(&self, descriptor: &content::linked::Descriptor) -> io::Result<()> {
        // Nothing is stored for a later resume: a hover link only describes the
        // roots, and delivery authority lives for this one transfer.
        descriptor.validate()
    }
    fn open(&self, node: NodeId, offset: u64) -> io::Result<crate::FileReader> {
        use std::io::{Seek, SeekFrom};
        let tree = self.demanded()?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(tree.path(node)?)?;
        file.seek(SeekFrom::Start(offset))?;
        struct Reader {
            file: File,
            _tree: Arc<Tree>,
        }
        impl Read for Reader {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.file.read(bytes)
            }
        }
        Ok(Box::new(Reader { file, _tree: tree }))
    }
    fn list(&self, node: NodeId, cursor: Option<DirectoryCursor>) -> io::Result<DirectoryPage> {
        let tree = self.demanded()?;
        let entry = tree
            .nodes
            .get(&node)
            .filter(|entry| entry.node.kind == NodeKind::Directory)
            .ok_or_else(|| content::unavailable(Unavailable::NoSuchItem))?;
        let children: Vec<_> = entry
            .children
            .iter()
            .filter_map(|child| tree.nodes.get(child).map(|entry| entry.node.clone()))
            .collect();
        content::namespace::page(node, 1, &children, cursor)
    }
    fn symlink_target(&self, node: NodeId) -> io::Result<String> {
        let tree = self.ready().ok_or(io::ErrorKind::WouldBlock)?;
        tree.nodes
            .get(&node)
            .and_then(|entry| entry.node.kind.symlink_target())
            .map(str::to_owned)
            .ok_or_else(|| content::unavailable(Unavailable::NoSuchItem))
    }
    fn metadata(&self, node: NodeId) -> io::Result<crate::FileMetadata> {
        let received = self
            .ready()
            .and_then(|tree| tree.nodes.get(&node).map(|entry| entry.node.clone()));
        // Before the transfer only the announced roots are known.
        let node = received
            .or_else(|| self.roots.iter().find(|root| root.id == node).cloned())
            .ok_or(io::ErrorKind::WouldBlock)?;
        let ContentSize::Known(size) = node.size else {
            return Err(io::ErrorKind::WouldBlock.into());
        };
        Ok(crate::FileMetadata {
            size,
            modified_ms: node.modified_ms,
            exec_bits: node.exec_bits,
        })
    }
    fn download(
        &self,
        check: &ReaderGuard,
        progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> io::Result<Vec<StoredFile>> {
        check()?;
        self.owner
            .upgrade()
            .ok_or_else(|| content::unavailable(Unavailable::Cancelled))?
            .start();
        let reported = std::cell::Cell::new((0, 0));
        let result = self.wait(&|| {
            check()?;
            let now = (self.bytes.load(Ordering::Acquire), self.done.load(Ordering::Acquire));
            if now != reported.replace(now) {
                progress(now.0, now.1);
            }
            Ok(())
        });
        match result {
            Ok(tree) => {
                progress(self.bytes.load(Ordering::Acquire), tree.stored.len() as u64);
                Ok(tree.stored.clone())
            }
            Err(error) => {
                // The delivery was cancelled from outside: stop our own worker too.
                self.cancel();
                Err(error)
            }
        }
    }
}

/// Clipboard file URLs backed by a plain batch. The transfer starts with the
/// first paste, never with the announcement.
pub(in crate::macos) struct PlainSource(pub Arc<PlainFiles>);
impl crate::macos::clipboard_files::FileUrlSource for PlainSource {
    fn prepare(
        &self,
        request: &crate::macos::clipboard_files::FileUrlRequest,
        current: &dyn Fn() -> bool,
    ) -> Result<crate::macos::clipboard_files::FileUrlPublication, crate::ClipboardError> {
        let unavailable = |reason| crate::ClipboardError::ContentUnavailable(reason);
        if !request.wait_for_demand(current) {
            return Err(unavailable(Unavailable::Cancelled));
        }
        self.0.start();
        let tree = self
            .0
            .wait(&|| {
                if current() {
                    Ok(())
                } else {
                    Err(content::unavailable(Unavailable::Cancelled))
                }
            })
            .map_err(|error| {
                self.0.cancel();
                unavailable(content::reason(&error))
            })?;
        let urls = objc2::rc::autoreleasepool(|_| {
            request
                .spec
                .inventory
                .roots
                .iter()
                .map(|root| {
                    tree.path(root.id)
                        .map(|path| (root.id, crate::macos::pasteboard::file_url_string(&path)))
                })
                .collect::<io::Result<HashMap<_, _>>>()
        })
        .map_err(|error| unavailable(content::reason(&error)))?;
        Ok(crate::macos::clipboard_files::FileUrlPublication {
            urls,
            lease: Box::new(PlainLease(self.0.clone())),
        })
    }
    fn published(&self, name: Option<&str>, count: u64) {
        self.0.published(name, count);
    }
    fn cancel(&self) {
        self.0.cancel();
    }
    fn channel(&self) -> crate::copy_diagnostics::Channel {
        crate::copy_diagnostics::Channel::Cache
    }
}
struct PlainLease(Arc<PlainFiles>);
impl crate::macos::clipboard_files::FileUrlLease for PlainLease {
    fn cancel(&self) {
        self.0.cancel();
    }
}

#[cfg(all(test, debug_assertions))]
mod tests;
