use super::*;
use crate::macos::clipboard_files::FileUrls;
use std::sync::atomic::AtomicUsize;

/// A remote selection kept in memory. Like the real remote namespace, native
/// reads go to the bound receiver and never to the source.
#[derive(Default)]
struct Source {
    nodes: Vec<(FileNode, Vec<u8>)>,
    opened: AtomicUsize,
    started: AtomicUsize,
    cancelled: AtomicUsize,
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    native: Mutex<Option<Weak<dyn NativeFiles>>>,
}
impl Source {
    fn receiver(&self) -> io::Result<Arc<dyn NativeFiles>> {
        self.native
            .lock()
            .unwrap()
            .as_ref()
            .and_then(Weak::upgrade)
            .ok_or_else(|| io::ErrorKind::WouldBlock.into())
    }
    fn find(&self, node: NodeId) -> io::Result<&(FileNode, Vec<u8>)> {
        self.nodes
            .iter()
            .find(|(entry, _)| entry.id == node)
            .ok_or_else(|| content::unavailable(Unavailable::NoSuchItem))
    }
}
impl Namespace for Source {
    fn start_native_delivery(&self) {
        self.started.fetch_add(1, Ordering::SeqCst);
    }
    fn cancel_native_delivery(&self) {
        self.cancelled.fetch_add(1, Ordering::SeqCst);
    }
    fn requires_native_files(&self) -> bool {
        true
    }
    fn bind_native(&self, native: Weak<dyn NativeFiles>) -> io::Result<()> {
        *self.native.lock().unwrap() = Some(native);
        Ok(())
    }
    fn native_lease(&self) -> io::Result<content::namespace::NativeLease> {
        self.receiver()?.lease()
    }
    fn native_consumed(&self, nodes: &[NodeId]) -> io::Result<()> {
        self.receiver()?.consumed(nodes)
    }
    fn native_open(&self, node: NodeId, offset: u64) -> Option<io::Result<crate::FileReader>> {
        Some(self.receiver().and_then(|native| native.open(node, offset)))
    }
    fn native_list(&self, node: NodeId, cursor: Option<DirectoryCursor>) -> Option<io::Result<DirectoryPage>> {
        Some(self.receiver().and_then(|native| native.list(node, cursor)))
    }
    fn native_metadata(&self, node: NodeId) -> Option<io::Result<crate::FileMetadata>> {
        Some(self.receiver().and_then(|native| native.metadata(node)))
    }
    fn roots(&self) -> Vec<FileNode> {
        self.nodes
            .iter()
            .filter(|(node, _)| node.parent.is_none())
            .map(|(node, _)| node.clone())
            .collect()
    }
    fn list(&self, node: NodeId, cursor: Option<DirectoryCursor>) -> io::Result<DirectoryPage> {
        let children: Vec<_> = self
            .nodes
            .iter()
            .filter(|(entry, _)| entry.parent == Some(node))
            .map(|(entry, _)| entry.clone())
            .collect();
        content::namespace::page(node, 1, &children, cursor)
    }
    fn select(&self, node: NodeId) -> io::Result<FileNode> {
        if let Some(gate) = &self.gate {
            let open = gate.0.lock().unwrap();
            drop(gate.1.wait_while(open, |open| !*open).unwrap());
        }
        self.find(node).map(|(node, _)| node.clone())
    }
    fn open(&self, node: NodeId, _: u64, _: u64) -> io::Result<crate::FileReader> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(io::Cursor::new(self.find(node)?.1.clone())))
    }
}

fn entry(id: u64, parent: Option<u64>, name: &str, kind: NodeKind, bytes: &[u8]) -> (FileNode, Vec<u8>) {
    let size = match &kind {
        NodeKind::File => ContentSize::Known(bytes.len() as u64),
        NodeKind::Directory => ContentSize::Unknown,
        NodeKind::Symlink(target) => ContentSize::Known(target.len() as u64),
    };
    (
        FileNode {
            id: NodeId(id),
            parent: parent.map(NodeId),
            name: name.into(),
            kind,
            size,
            version: 1,
            modified_ms: Some(1_700_000_000_000),
            exec_bits: None,
        },
        bytes.into(),
    )
}
fn file(id: u64, parent: Option<u64>, name: &str, bytes: &[u8]) -> (FileNode, Vec<u8>) {
    entry(id, parent, name, NodeKind::File, bytes)
}
fn directory(id: u64, parent: Option<u64>, name: &str) -> (FileNode, Vec<u8>) {
    entry(id, parent, name, NodeKind::Directory, b"")
}
fn source(nodes: Vec<(FileNode, Vec<u8>)>) -> Arc<Source> {
    Arc::new(Source {
        nodes,
        ..Default::default()
    })
}
/// A folder with a nested folder, a link and a file, next to one loose file.
fn tree() -> Vec<(FileNode, Vec<u8>)> {
    vec![
        directory(1, None, "Project"),
        file(2, Some(1), "notes.txt", b"notes"),
        directory(3, Some(1), "assets"),
        file(4, Some(3), "logo.bin", &[7u8; 3 * BLOCK / 2]),
        entry(5, Some(1), "latest", NodeKind::Symlink("assets/logo.bin".into()), b""),
        file(6, None, "loose.txt", b"loose"),
    ]
}
fn receive(plain: &Arc<PlainFiles>) -> io::Result<Vec<StoredFile>> {
    plain.download(&(Arc::new(|| Ok(())) as ReaderGuard), &|_, _| {})
}
fn batches(cache: &Path) -> Vec<PathBuf> {
    match fs::read_dir(cache) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect(),
        Err(_) => Vec::new(),
    }
}
fn read(plain: &PlainFiles, node: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    plain.open(NodeId(node), 0).unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn nothing_is_fetched_or_created_before_a_drop_or_paste() {
    let temp = tempfile::tempdir().unwrap();
    let cache = temp.path().join("cache");
    let files = source(tree());
    let plain = PlainFiles::bound_in(&cache, files.clone());
    // A promise takes its lease and asks for the announced size while hovering.
    let lease = files.native_lease().unwrap();
    assert_eq!(plain.metadata(NodeId(6)).unwrap().size, 5);
    assert_eq!(
        plain.metadata(NodeId(1)).unwrap_err().kind(),
        io::ErrorKind::WouldBlock,
        "a folder has no size before it is received"
    );
    drop(lease);
    plain.cancel();
    assert!(!cache.exists());
    assert_eq!(files.opened.load(Ordering::SeqCst), 0);
    assert_eq!(files.started.load(Ordering::SeqCst), 0);
    assert_eq!(
        files.cancelled.load(Ordering::SeqCst),
        0,
        "an idle receiver has no delivery of its own to cancel"
    );
    assert_eq!(content::reason(&receive(&plain).unwrap_err()), Unavailable::Cancelled);
}

#[test]
fn a_tree_is_received_whole_and_served_from_disk() {
    use std::os::unix::fs::MetadataExt;
    let temp = tempfile::tempdir().unwrap();
    let cache = temp.path().join("cache");
    let files = source(tree());
    let plain = PlainFiles::bound_in(&cache, files.clone());
    let progress = Mutex::new(Vec::new());
    let stored = plain
        .download(&(Arc::new(|| Ok(())) as ReaderGuard), &|bytes, count| {
            progress.lock().unwrap().push((bytes, count))
        })
        .unwrap();
    let total = 5 + 5 + (3 * BLOCK / 2) as u64;
    assert_eq!(
        stored.iter().map(|file| (file.node.0, file.size)).collect::<Vec<_>>(),
        [(2, 5), (4, (3 * BLOCK / 2) as u64), (6, 5)]
    );
    assert_eq!(progress.lock().unwrap().last(), Some(&(total, 3)));
    assert_eq!(files.started.load(Ordering::SeqCst), 1);
    assert_eq!(files.opened.load(Ordering::SeqCst), 3);

    let batches = batches(&cache);
    assert_eq!(batches.len(), 1);
    let batch = &batches[0];
    assert_eq!(batch.extension().unwrap(), "ready");
    let root = batch.join("files");
    assert_eq!(fs::read(root.join("Project/notes.txt")).unwrap(), b"notes");
    assert_eq!(
        fs::read(root.join("Project/assets/logo.bin")).unwrap().len(),
        3 * BLOCK / 2
    );
    assert_eq!(
        fs::read_link(root.join("Project/latest")).unwrap(),
        Path::new("assets/logo.bin")
    );
    assert_eq!(fs::read(root.join("loose.txt")).unwrap(), b"loose");
    let metadata = fs::metadata(root.join("loose.txt")).unwrap();
    assert_eq!(metadata.mtime(), 1_700_000_000);
    assert_eq!(fs::metadata(batch).unwrap().mode() & 0o777, 0o700);
    let record = cleanup::load(batch).unwrap();
    assert_eq!(record.bytes, total);
    assert!(record.clipboard.is_none());

    // Native consumers read the received copy and never the source again.
    assert_eq!(read(&plain, 2), b"notes");
    let mut tail = Vec::new();
    plain.open(NodeId(6), 2).unwrap().read_to_end(&mut tail).unwrap();
    assert_eq!(tail, b"ose");
    let page = plain.list(NodeId(1), None).unwrap();
    assert_eq!(
        page.entries.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(),
        ["notes.txt", "assets", "latest"]
    );
    assert!(page.next.is_none());
    assert_eq!(plain.symlink_target(NodeId(5)).unwrap(), "assets/logo.bin");
    assert_eq!(plain.metadata(NodeId(4)).unwrap().size, (3 * BLOCK / 2) as u64);
    assert_eq!(
        content::reason(&plain.list(NodeId(2), None).unwrap_err()),
        Unavailable::NoSuchItem
    );
    assert_eq!(files.opened.load(Ordering::SeqCst), 3);
    // A second delivery request reports the same batch.
    assert_eq!(receive(&plain).unwrap().len(), 3);
    assert_eq!(files.opened.load(Ordering::SeqCst), 3);
}

#[test]
fn names_that_collide_on_disk_are_kept_apart() {
    let temp = tempfile::tempdir().unwrap();
    let files = source(vec![
        file(1, None, "report.txt", b"first"),
        file(2, None, "report.txt", b"second"),
        directory(3, None, "report.txt"),
    ]);
    let plain = PlainFiles::bound_in(temp.path(), files);
    receive(&plain).unwrap();
    assert_eq!(read(&plain, 1), b"first");
    assert_eq!(read(&plain, 2), b"second");
    let root = batches(temp.path())[0].join("files");
    let mut names: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["report (2).txt", "report (3).txt", "report.txt"]);
}

#[test]
fn cancelling_a_running_transfer_removes_the_partial_batch() {
    let temp = tempfile::tempdir().unwrap();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let files = Arc::new(Source {
        nodes: tree(),
        gate: Some(gate.clone()),
        ..Default::default()
    });
    let plain = PlainFiles::bound_in(temp.path(), files.clone());
    let waiting = plain.clone();
    let reader = std::thread::spawn(move || content::reason(&waiting.open(NodeId(6), 0).err().unwrap()));
    let until = Instant::now() + Duration::from_secs(5);
    while !batches(temp.path())
        .iter()
        .any(|batch| batch.join("files/Project").is_dir())
    {
        assert!(Instant::now() < until, "the worker never reached the source");
        std::thread::sleep(Duration::from_millis(5));
    }
    plain.cancel();
    assert_eq!(reader.join().unwrap(), Unavailable::Cancelled);
    assert_eq!(files.cancelled.load(Ordering::SeqCst), 1);
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    let until = Instant::now() + Duration::from_secs(5);
    while !batches(temp.path()).is_empty() {
        assert!(Instant::now() < until, "the cancelled worker left its partial batch");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(content::reason(&receive(&plain).unwrap_err()), Unavailable::Cancelled);
}

#[test]
fn a_file_that_ends_early_fails_the_whole_batch() {
    let temp = tempfile::tempdir().unwrap();
    let mut short = file(2, None, "short.bin", b"abc");
    short.0.size = ContentSize::Known(5);
    let files = source(vec![file(1, None, "whole.txt", b"whole"), short]);
    let plain = PlainFiles::bound_in(temp.path(), files);
    assert_eq!(content::reason(&receive(&plain).unwrap_err()), Unavailable::ReadFailed);
    assert!(
        batches(temp.path()).is_empty(),
        "no part of a failed batch stays on disk"
    );
    assert_eq!(
        content::reason(&plain.open(NodeId(1), 0).err().unwrap()),
        Unavailable::ReadFailed
    );
}

#[test]
fn a_cancelled_delivery_stops_the_worker() {
    let temp = tempfile::tempdir().unwrap();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let files = Arc::new(Source {
        nodes: tree(),
        gate: Some(gate.clone()),
        ..Default::default()
    });
    let plain = PlainFiles::bound_in(temp.path(), files.clone());
    let stopped = Arc::new(AtomicBool::new(false));
    let check = stopped.clone();
    let check: ReaderGuard = Arc::new(move || {
        if check.load(Ordering::Acquire) {
            Err(content::unavailable(Unavailable::Cancelled))
        } else {
            Ok(())
        }
    });
    let delivering = plain.clone();
    let delivery = std::thread::spawn(move || content::reason(&delivering.download(&check, &|_, _| {}).unwrap_err()));
    stopped.store(true, Ordering::Release);
    assert_eq!(delivery.join().unwrap(), Unavailable::Cancelled);
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    let until = Instant::now() + Duration::from_secs(5);
    while !batches(temp.path()).is_empty() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_delivered_batch_goes_with_its_last_reader_and_an_unclaimed_one_stays() {
    for delivered in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let files = source(tree());
        let plain = PlainFiles::bound_in(temp.path(), files.clone());
        receive(&plain).unwrap();
        let batch = batches(temp.path()).remove(0);
        // One root of two reached its target: the other may still be wanted.
        plain.consumed(&[NodeId(1)]).unwrap();
        if delivered {
            plain.consumed(&[NodeId(6)]).unwrap();
        }
        let reader = plain.open(NodeId(2), 0).unwrap();
        let scan = cleanup::scan(temp.path(), true, true, received::now()).unwrap();
        assert_eq!(scan.removed, 0, "a live receiver protects its batch from clearing");
        drop(plain);
        drop(files);
        assert!(batch.exists(), "an open reader still holds the batch");
        drop(reader);
        assert_eq!(batch.exists(), !delivered);
        if !delivered {
            let scan = cleanup::scan(temp.path(), true, true, received::now()).unwrap();
            assert!(scan.removed > 0, "an unclaimed batch is ordinary cache content");
            assert!(!batch.exists());
        }
    }
}

#[test]
fn cleanup_counts_received_links_and_never_follows_one() {
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("kept"), b"kept").unwrap();
    let files = source(tree());
    let plain = PlainFiles::bound_in(temp.path(), files.clone());
    receive(&plain).unwrap();
    drop(plain);
    drop(files);
    let batch = batches(temp.path()).remove(0);
    std::os::unix::fs::symlink(outside.path(), batch.join("files/Project/planted")).unwrap();
    // A link beside the received content is not something a receiver wrote.
    std::os::unix::fs::symlink(outside.path(), batch.join("planted")).unwrap();
    let scan = cleanup::scan(temp.path(), true, true, received::now()).unwrap();
    assert!(scan.incomplete);
    assert_eq!(scan.removed, 0);
    assert!(batch.exists());
    fs::remove_file(batch.join("planted")).unwrap();
    let scan = cleanup::scan(temp.path(), true, true, received::now()).unwrap();
    assert!(!scan.incomplete);
    assert!(scan.removed >= (3 * BLOCK / 2) as u64);
    assert!(!batch.exists());
    assert_eq!(fs::read(outside.path().join("kept")).unwrap(), b"kept");
}

struct Contents {
    inventory: crate::model::Inventory,
    files: Arc<dyn Namespace>,
}
impl content::Provider for Contents {
    fn inventory(&self) -> crate::model::Inventory {
        self.inventory.clone()
    }
    fn open(&self, _: crate::model::RepresentationId) -> io::Result<crate::FileReader> {
        panic!("a file offer has no other representation to read")
    }
    fn translator(&self) -> Arc<dyn content::Translator> {
        panic!("no translation for file roots")
    }
    fn namespace(&self) -> Option<Arc<dyn Namespace>> {
        Some(self.files.clone())
    }
}
/// The files of a Windows selection as they reach a Mac.
fn spec(files: Arc<Source>) -> NativeSpec {
    use content::Provider;
    let mut inventory = content::tests::fixture().inventory();
    inventory.platform = oink_foundation::clipboard::ClipPlatform::Windows;
    inventory.items.clear();
    inventory.roots = files.roots();
    let contents = content::namespace::Files::new(files.clone(), crate::sync::files::TargetOs::current()).unwrap();
    NativeSpec {
        inventory: inventory.clone(),
        contents: Arc::new(Contents { inventory, files }),
        files: contents.roots().to_vec(),
        file_contents: Some(contents),
        sensitivity: crate::Sensitivity::Normal,
    }
}

#[test]
fn a_drag_whose_files_already_have_a_receiver_is_not_promised() {
    let temp = tempfile::tempdir().unwrap();
    let files = source(tree());
    let spec = spec(files.clone());
    let _earlier = PlainFiles::bound_in(temp.path(), files.clone());
    assert_eq!(
        content::reason(&PlainFiles::for_drag(&spec).unwrap_err()),
        Unavailable::Unsupported
    );
    assert_eq!(files.opened.load(Ordering::SeqCst), 0);
}

#[test]
fn a_paste_starts_the_transfer_and_gets_urls_of_the_plain_copy() {
    let temp = tempfile::tempdir().unwrap();
    let files = source(tree());
    let plain = PlainFiles::bound_in(temp.path(), files.clone());
    let urls = FileUrls::with_source(spec(files.clone()), Arc::new(PlainSource(plain))).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        files.opened.load(Ordering::SeqCst),
        0,
        "announcing an offer fetches nothing"
    );
    assert!(batches(temp.path()).is_empty());
    let _callback = content::native_read::Callback::begin();
    let folder = urls.read(NodeId(1)).unwrap();
    let loose = urls.read(NodeId(6)).unwrap();
    let path = |url: &str| {
        let url = objc2_foundation::NSURL::URLWithString(&objc2_foundation::NSString::from_str(url)).unwrap();
        PathBuf::from(url.path().unwrap().to_string())
    };
    assert_eq!(
        fs::read(path(&folder).join("assets/logo.bin")).unwrap().len(),
        3 * BLOCK / 2
    );
    assert_eq!(fs::read(path(&loose)).unwrap(), b"loose");
    assert!(path(&loose).starts_with(temp.path().canonicalize().unwrap()) || path(&loose).starts_with(temp.path()));
    // The pasted paths outlive a replaced clipboard for the cache's retention.
    urls.cancel();
    assert_eq!(fs::read(path(&loose)).unwrap(), b"loose");
    assert_eq!(files.cancelled.load(Ordering::SeqCst), 0);
}

#[test]
fn a_replaced_clipboard_offer_never_starts_a_transfer() {
    let temp = tempfile::tempdir().unwrap();
    let files = source(tree());
    let plain = PlainFiles::bound_in(temp.path(), files.clone());
    let urls = FileUrls::with_source(spec(files.clone()), Arc::new(PlainSource(plain.clone()))).unwrap();
    urls.cancel();
    assert_eq!(content::reason(&receive(&plain).unwrap_err()), Unavailable::Cancelled);
    assert_eq!(files.opened.load(Ordering::SeqCst), 0);
    assert!(batches(temp.path()).is_empty());
}

#[test]
fn a_promised_drag_offers_no_file_url_and_is_fulfilled_from_the_plain_copy() {
    use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
    objc2::rc::autoreleasepool(|_| {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache");
        let files = source(tree());
        let plain = PlainFiles::bound_in(&cache, files.clone());
        let (writers, proxies) = crate::macos::dnd::proxy::promised_drag(&spec(files.clone())).unwrap();
        assert_eq!(writers.len(), 2, "one dragged item for each root");
        assert_eq!(proxies.len(), 2);
        let board = NSPasteboard::pasteboardWithUniqueName();
        for writer in &writers {
            let types: Vec<_> = writer
                .writableTypesForPasteboard(&board)
                .iter()
                .map(|ty| ty.to_string())
                .collect();
            assert!(
                !types.iter().any(|ty| ty == "public.file-url"),
                "no path exists before the drop: {types:?}"
            );
            assert!(
                types.iter().any(|ty| ty == "com.apple.NSFilePromiseItemMetaData"),
                "the file is offered as a promise: {types:?}"
            );
        }
        assert_eq!(
            files.opened.load(Ordering::SeqCst),
            0,
            "building the drag fetches nothing"
        );
        assert!(!cache.exists());

        let target = temp.path().join("target");
        fs::create_dir(&target).unwrap();
        assert!(crate::macos::dnd::proxy::write_promise(
            &writers[0],
            &target.join("Project")
        ));
        assert_eq!(fs::read(target.join("Project/notes.txt")).unwrap(), b"notes");
        assert_eq!(
            fs::read(target.join("Project/assets/logo.bin")).unwrap().len(),
            3 * BLOCK / 2
        );
        assert_eq!(
            fs::read_link(target.join("Project/latest")).unwrap(),
            Path::new("assets/logo.bin")
        );
        assert!(crate::macos::dnd::proxy::write_promise(
            &writers[1],
            &target.join("loose.txt")
        ));
        assert_eq!(fs::read(target.join("loose.txt")).unwrap(), b"loose");
        assert_eq!(
            files.opened.load(Ordering::SeqCst),
            3,
            "one transfer serves both promises"
        );
        // A target that cannot be written reports failure and consumes nothing.
        assert!(!crate::macos::dnd::proxy::write_promise(
            &writers[1],
            &target.join("missing/loose.txt")
        ));

        // Both roots reached the target. The copy in the cache goes once the
        // drag's writers and the receiver are gone.
        let batch = batches(&cache).remove(0);
        drop(plain);
        assert!(batch.exists(), "pending promises keep their copy");
        drop(writers);
        drop(proxies);
        drop(files);
        assert!(!batch.exists());
        assert_eq!(fs::read(target.join("loose.txt")).unwrap(), b"loose");
    });
}

/// AppKit raises an exception for a promise whose type is no kind of file, and
/// the drag never starts. A plain extension lookup returns such a type for every
/// extension that no application on this Mac has declared.
#[test]
fn a_promised_drag_takes_files_of_types_this_mac_does_not_know() {
    use objc2_app_kit::NSFilePromiseProvider;
    use objc2_core_foundation::CFString;
    let is_data = |ty: &str| {
        // SAFETY: a query of the type registry with two retained strings.
        #[allow(deprecated)]
        unsafe {
            objc2_core_services::UTTypeConformsTo(&CFString::from_str(ty), &CFString::from_str("public.data"))
        }
    };
    objc2::rc::autoreleasepool(|_| {
        let temp = tempfile::tempdir().unwrap();
        let names = [
            "song.ncm",
            "SONG.NCM",
            "report.meldow-undeclared",
            "报告.未知类型",
            "archive.part 1",
            "trailing.",
            "no extension",
            "slides.key",
            "notes.txt",
        ];
        let nodes = (1..).zip(names).map(|(id, name)| file(id, None, name, name.as_bytes()));
        let files = source(nodes.collect());
        let _plain = PlainFiles::bound_in(&temp.path().join("cache"), files.clone());
        let (writers, _proxies) = crate::macos::dnd::proxy::promised_drag(&spec(files)).unwrap();
        assert_eq!(writers.len(), names.len());
        for (writer, name) in writers.iter().zip(names) {
            let provider = writer.clone().downcast::<NSFilePromiseProvider>().unwrap();
            let ty = provider.fileType().to_string();
            assert!(is_data(&ty), "{name} is promised as {ty}");
            assert!(name != "notes.txt" || ty == "public.plain-text", "a known type is kept");
            let target = temp.path().join("received");
            assert!(crate::macos::dnd::proxy::write_promise(writer, &target));
            assert_eq!(fs::read(&target).unwrap(), name.as_bytes());
            fs::remove_file(&target).unwrap();
        }
    });
}
