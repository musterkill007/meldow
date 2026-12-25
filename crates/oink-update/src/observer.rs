//! The journal as the service sees it while a worker writes it.
//!
//! Windows refuses to replace a file while anyone has it open, and a worker up
//! to 0.4.6 gives up its whole update when that happens to the journal. The
//! service therefore finds the journal in the listing of its directory, which
//! opens no file, and reads every published stage once.
use crate::{Error, transaction::Journal};
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime},
};

/// Longer than a writer takes from creating `pending.new` to renaming it.
const REPLACEMENT: Duration = Duration::from_millis(100);

/// Time and length of a file. They tell one stage from the next: stages that
/// follow each other differ in length, should the clock not have moved. Only
/// `Prepared` and `Stopping` are equally long, and only the shown phase tells
/// those apart.
pub type Entry = (SystemTime, u64);

#[derive(Debug, Default)]
pub struct Observer(Option<(Entry, Journal)>);

impl Observer {
    pub const fn new() -> Self {
        Self(None)
    }
    /// The journal in `directory`, or `None` when no transaction is running.
    pub fn journal(
        &mut self,
        directory: &Path,
        read: impl Fn(&Path) -> Result<Vec<u8>, Error>,
    ) -> Result<Option<Journal>, Error> {
        self.observe(directory, REPLACEMENT, read)
    }
    fn observe(
        &mut self,
        directory: &Path,
        patience: Duration,
        read: impl Fn(&Path) -> Result<Vec<u8>, Error>,
    ) -> Result<Option<Journal>, Error> {
        let path = directory.join("pending.json");
        let deadline = Instant::now() + patience;
        loop {
            let Some(entry) = listed(&path)? else {
                self.0 = None;
                return Ok(None);
            };
            if let Some((seen, journal)) = &self.0
                && *seen == entry
            {
                return Ok(Some(journal.clone()));
            }
            let waiting = Instant::now() < deadline;
            // The writer is about to rename the next stage over this one, and
            // reading now could make that fail. A file left behind by a writer
            // that died only costs this wait.
            if waiting && listed(&path.with_extension("new"))?.is_some() {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            match read(&path).and_then(|bytes| Journal::parse(&bytes)) {
                Ok(journal) => {
                    self.0 = Some((entry, journal.clone()));
                    return Ok(Some(journal));
                }
                // The transaction ended or moved on after the listing.
                Err(_) if waiting && listed(&path)? != Some(entry) => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// Looks a file up in the listing of its directory, without opening the file.
pub fn listed(path: &Path) -> Result<Option<Entry>, Error> {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(Error::Storage);
    };
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Storage),
    };
    for entry in entries {
        let entry = entry.map_err(|_| Error::Storage)?;
        if entry.file_name() == name {
            // Windows delivers these values with the listing. Elsewhere the
            // file may be gone by now.
            let Ok(metadata) = entry.metadata() else {
                return Ok(None);
            };
            let modified = metadata.modified().map_err(|_| Error::Storage)?;
            return Ok(Some((modified, metadata.len())));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::Stage;
    use std::cell::Cell;

    const LONG: Duration = Duration::from_secs(20);

    fn write(path: &Path, stage: Stage, second: u64) {
        let mut journal = Journal::new("a".repeat(32), 1, 2, "b".repeat(64)).unwrap();
        journal.stage = stage;
        std::fs::write(path, serde_json::to_vec(&journal).unwrap()).unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(second))
            .unwrap();
    }
    fn publish(directory: &Path, stage: Stage, second: u64) {
        let temporary = directory.join("pending.new");
        write(&temporary, stage, second);
        std::fs::rename(temporary, directory.join("pending.json")).unwrap();
    }
    fn stored(path: &Path) -> Result<Vec<u8>, Error> {
        std::fs::read(path).map_err(|_| Error::Storage)
    }

    #[test]
    fn every_published_stage_is_read_once() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path();
        let reads = Cell::new(0);
        let mut observer = Observer::new();
        let mut stage = || {
            observer
                .journal(directory, |path| {
                    reads.set(reads.get() + 1);
                    stored(path)
                })
                .unwrap()
                .map(|journal| journal.stage)
        };
        assert_eq!(stage(), None);
        for (second, published) in [Stage::Replacing, Stage::Starting, Stage::HealthCheck]
            .into_iter()
            .enumerate()
        {
            publish(directory, published, second as u64);
            assert_eq!(stage(), Some(published));
            // The worker and the service write other files in between.
            std::fs::write(directory.join("policy.json"), b"{}").unwrap();
            assert_eq!(stage(), Some(published));
            assert_eq!(reads.get(), second + 1);
        }
        // The next stage is only being written: nothing to read yet.
        write(&directory.join("pending.new"), Stage::Committed, 9);
        assert_eq!(stage(), Some(Stage::HealthCheck));
        assert_eq!(reads.get(), 3);
        std::fs::remove_file(directory.join("pending.json")).unwrap();
        assert_eq!(stage(), None);
        assert_eq!(reads.get(), 3);
    }

    #[test]
    fn a_stage_about_to_be_replaced_is_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path();
        publish(directory, Stage::Starting, 1);
        write(&directory.join("pending.new"), Stage::HealthCheck, 2);
        let worker = std::thread::spawn({
            let directory = directory.to_owned();
            move || {
                std::thread::sleep(Duration::from_millis(50));
                std::fs::rename(directory.join("pending.new"), directory.join("pending.json")).unwrap();
            }
        });
        let journal = Observer::new()
            .observe(directory, LONG, |path| {
                assert!(!path.with_extension("new").exists(), "read during the replacement");
                stored(path)
            })
            .unwrap();
        worker.join().unwrap();
        assert_eq!(journal.unwrap().stage, Stage::HealthCheck);
    }

    #[test]
    fn a_file_left_by_a_dead_writer_does_not_hide_the_journal() {
        let directory = tempfile::tempdir().unwrap();
        publish(directory.path(), Stage::Recovering, 1);
        std::fs::write(directory.path().join("pending.new"), b"interrupted").unwrap();
        let journal = Observer::new().observe(directory.path(), Duration::from_millis(20), stored);
        assert_eq!(journal.unwrap().unwrap().stage, Stage::Recovering);
    }

    #[test]
    fn a_transaction_that_ends_during_the_read_is_over() {
        let directory = tempfile::tempdir().unwrap();
        publish(directory.path(), Stage::Committed, 1);
        let journal = Observer::new().observe(directory.path(), LONG, |path| {
            std::fs::remove_file(path).unwrap();
            stored(path)
        });
        assert_eq!(journal, Ok(None));
    }

    #[test]
    fn a_journal_that_cannot_be_read_is_not_taken_for_none() {
        let directory = tempfile::tempdir().unwrap();
        publish(directory.path(), Stage::Replacing, 1);
        let mut observer = Observer::new();
        let refused = observer.observe(directory.path(), LONG, |_| Err(Error::Storage));
        assert_eq!(refused, Err(Error::Storage));
        // The failure is not remembered.
        let journal = observer.observe(directory.path(), LONG, stored).unwrap();
        assert_eq!(journal.unwrap().stage, Stage::Replacing);
    }

    #[test]
    fn a_missing_directory_holds_no_file() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(listed(&directory.path().join("missing/health.json")), Ok(None));
        assert_eq!(listed(&directory.path().join("health.json")), Ok(None));
    }
}
