//! A process-lifetime cache of what linking reads from each sibling's index.
//!
//! `explore` and `analyze_impact` read a sibling's contracts, facts, calls and routes on every
//! call. Those rows only change when the sibling is indexed again, so a read stays valid until
//! then. An entry is served only when both checks say the index has not been written since it
//! was read:
//!
//! - the identity, size and modification times of `index.db` and `index.db-wal`. A write lands
//!   in the WAL first and a checkpoint copies it into the database file, so one of the two
//!   files moves with every change; a replaced file has a new inode.
//! - SQLite's `PRAGMA data_version` on the connection the entry keeps open. It changes when
//!   *another* connection, in this process or another, commits, and it is the one signal that
//!   does not depend on file timestamps. It is only meaningful on a connection that outlives
//!   the read, so an entry owns the read-only connection it was read through.
//!
//! The marks are taken before the rows are read (the version first: the first read through a
//! connection is what creates a missing WAL file): a write that lands during the read leaves the
//! entry already out of date, so the next call reads again. Anything that cannot be checked
//! (the file is gone, the connection errors, the sibling is locked) drops the entry and reads
//! afresh, which reports the failure the usual way. A failed read is never cached.

use super::{SiblingState, open_read_only};
use sch_core::stat_file;
use sch_graph::crossrepo::RepoData;
use sch_store::Store;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

/// Siblings kept at once; the one read longest ago is dropped first.
pub(super) const MAX_CACHED_SIBLINGS: usize = 16;

pub(super) static CACHE: LazyLock<SiblingCache> =
    LazyLock::new(|| SiblingCache::new(MAX_CACHED_SIBLINGS));

type FileMark = Option<(u64, i64, i64, u64)>;

/// Identity and change marks of the two files a write to a WAL database lands in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    db: FileMark,
    wal: FileMark,
}

impl Stamp {
    fn of(db: &Path) -> Stamp {
        let mut wal = db.as_os_str().to_owned();
        wal.push("-wal");
        Stamp {
            db: file_mark(db),
            wal: file_mark(Path::new(&wal)),
        }
    }
}

fn file_mark(path: &Path) -> FileMark {
    stat_file(path)
        .ok()
        .map(|s| (s.size, s.mtime_ns, s.ctime_ns, s.inode))
}

fn data_version(store: &Store) -> Result<i64, String> {
    store
        .connection()
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .map_err(|e| e.to_string())
}

struct Entry {
    name: String,
    db: PathBuf,
    stamp: Stamp,
    version: i64,
    store: Store,
    state: SiblingState,
    data: Arc<RepoData>,
    /// Whether the index has the lookup plain references need; it can only change with a write,
    /// which retires the entry.
    plain_index: bool,
}

impl Entry {
    fn is_current(&self) -> bool {
        Stamp::of(&self.db) == self.stamp
            && data_version(&self.store).is_ok_and(|v| v == self.version)
    }
}

pub(super) struct SiblingCache {
    entries: Mutex<Vec<Entry>>,
    capacity: usize,
}

impl SiblingCache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            capacity,
        }
    }

    /// The sibling named `name` whose index is `db`: from the cache while the index is
    /// unchanged, otherwise read through `load` on a fresh read-only connection.
    pub(super) fn read(
        &self,
        name: &str,
        db: &Path,
        load: impl FnOnce(&Store) -> Result<(SiblingState, RepoData), String>,
    ) -> Result<(SiblingState, Arc<RepoData>), String> {
        if let Some(entry) = self.take(name, db)
            && entry.is_current()
        {
            let hit = (entry.state.clone(), Arc::clone(&entry.data));
            self.put(entry);
            return Ok(hit);
        }
        let store = open_read_only(db)?;
        let version = data_version(&store)?;
        let stamp = Stamp::of(db);
        let (state, data) = load(&store)?;
        let plain_index = store
            .has_hint_target_index()
            .map_err(|e| format!("{e:#}"))?;
        let data = Arc::new(data);
        self.put(Entry {
            name: name.to_string(),
            db: db.to_path_buf(),
            stamp,
            version,
            store,
            state: state.clone(),
            data: Arc::clone(&data),
            plain_index,
        });
        Ok((state, data))
    }

    /// A read-only connection to the sibling index `db` for lookups of single names, without
    /// reading what linking reads. The cached connection is used while its entry is current
    /// and handed back when the lease ends; a changed or never-read index gets a connection of
    /// its own that is dropped afterwards, and the stale entry is not put back, so the next
    /// `read` loads afresh. Answers therefore never come from rows older than the file.
    pub(super) fn lease(&self, name: &str, db: &Path) -> Result<Lease<'_>, String> {
        if let Some(entry) = self.take(name, db)
            && entry.is_current()
        {
            return Ok(Lease {
                cache: self,
                cached: Some(entry),
                fresh: None,
            });
        }
        Ok(Lease {
            cache: self,
            cached: None,
            fresh: Some(open_read_only(db)?),
        })
    }

    /// The entry leaves the cache while it is checked, so no lock is held across a database call.
    fn take(&self, name: &str, db: &Path) -> Option<Entry> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let at = entries.iter().position(|e| e.name == name && e.db == db)?;
        Some(entries.remove(at))
    }

    fn put(&self, entry: Entry) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|e| !(e.name == entry.name && e.db == entry.db));
        entries.push(entry);
        if entries.len() > self.capacity {
            entries.remove(0);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// A sibling connection on loan from the cache; see `SiblingCache::lease`.
pub(super) struct Lease<'a> {
    cache: &'a SiblingCache,
    cached: Option<Entry>,
    fresh: Option<Store>,
}

impl Lease<'_> {
    pub(super) fn store(&self) -> &Store {
        match (&self.cached, &self.fresh) {
            (Some(entry), _) => &entry.store,
            (None, Some(store)) => store,
            (None, None) => unreachable!("a lease holds a connection from its creation"),
        }
    }

    /// Whether the sibling's index can answer plain-reference lookups without scanning.
    pub(super) fn has_plain_index(&self) -> Result<bool, String> {
        match &self.cached {
            Some(entry) => Ok(entry.plain_index),
            None => self
                .store()
                .has_hint_target_index()
                .map_err(|e| format!("{e:#}")),
        }
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if let Some(entry) = self.cached.take() {
            self.cache.put(entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::sync_index_force;
    use sch_core::Config;
    use std::cell::Cell;
    use std::fs;

    const ROUTE_A: (&str, &str) = (
        "a.js",
        "const router = express.Router();\nfunction listA(req, res) {}\nrouter.get('/a', listA);\n",
    );
    const ROUTE_B: (&str, &str) = (
        "b.js",
        "const router = express.Router();\nfunction listB(req, res) {}\nrouter.get('/b', listB);\n",
    );

    fn write(dir: &Path, files: &[(&str, &str)]) {
        for (rel, body) in files {
            fs::write(dir.join(rel), body).unwrap();
        }
    }

    fn index(dir: &Path) {
        let cfg = Config::for_project(dir);
        let mut store = Store::open(&cfg.db_path).unwrap();
        sync_index_force(&cfg, &mut store).unwrap();
    }

    fn indexed(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), files);
        index(dir.path());
        let db = Config::for_project(dir.path())
            .db_path
            .canonicalize()
            .unwrap();
        (dir, db)
    }

    /// Reads through `cache`, counting how often the index was actually read.
    fn read(
        cache: &SiblingCache,
        name: &str,
        db: &Path,
        loads: &Cell<usize>,
    ) -> Result<(SiblingState, Arc<RepoData>), String> {
        cache.read(name, db, |store| {
            loads.set(loads.get() + 1);
            let data = RepoData::load(name, store).map_err(|e| e.to_string())?;
            Ok((SiblingState::Ready, data))
        })
    }

    fn route_paths(data: &RepoData) -> Vec<String> {
        let mut paths: Vec<String> = data.routes.iter().map(|r| r.path.clone()).collect();
        paths.sort();
        paths
    }

    #[test]
    fn an_unchanged_sibling_is_read_once() {
        let (_dir, db) = indexed(&[ROUTE_A]);
        let (cache, loads) = (SiblingCache::new(4), Cell::new(0));
        let (_, first) = read(&cache, "s", &db, &loads).unwrap();
        let (_, second) = read(&cache, "s", &db, &loads).unwrap();
        assert_eq!(loads.get(), 1);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(route_paths(&first), ["/a"]);
    }

    #[test]
    fn a_sibling_indexed_again_by_another_connection_is_read_again() {
        let (dir, db) = indexed(&[ROUTE_A]);
        let (cache, loads) = (SiblingCache::new(4), Cell::new(0));
        let (_, before) = read(&cache, "s", &db, &loads).unwrap();
        assert_eq!(route_paths(&before), ["/a"]);

        write(dir.path(), &[ROUTE_B]);
        index(dir.path());
        let (_, after) = read(&cache, "s", &db, &loads).unwrap();
        assert_eq!(loads.get(), 2);
        assert_eq!(route_paths(&after), ["/a", "/b"]);

        fs::remove_file(dir.path().join(ROUTE_A.0)).unwrap();
        index(dir.path());
        let (_, gone) = read(&cache, "s", &db, &loads).unwrap();
        assert_eq!(route_paths(&gone), ["/b"]);
    }

    #[test]
    fn an_index_file_replaced_by_another_is_read_again() {
        let (dir, db) = indexed(&[ROUTE_A]);
        let (cache, loads) = (SiblingCache::new(4), Cell::new(0));
        read(&cache, "s", &db, &loads).unwrap();

        for suffix in ["", "-wal", "-shm"] {
            let mut file = db.as_os_str().to_owned();
            file.push(suffix);
            let _ = fs::remove_file(file);
        }
        fs::remove_file(dir.path().join(ROUTE_A.0)).unwrap();
        write(dir.path(), &[ROUTE_B]);
        index(dir.path());
        let (_, replaced) = read(&cache, "s", &db, &loads).unwrap();
        assert_eq!(loads.get(), 2);
        assert_eq!(route_paths(&replaced), ["/b"]);
    }

    /// The signal the cache relies on: a read-only connection that stays open sees a commit of
    /// another connection, and sees nothing while nothing is committed.
    #[test]
    fn data_version_follows_commits_of_another_connection() {
        let (_dir, db) = indexed(&[ROUTE_A]);
        let reader = open_read_only(&db).unwrap();
        let first = data_version(&reader).unwrap();
        assert_eq!(data_version(&reader).unwrap(), first);

        let writer = Store::open(&db).unwrap();
        writer.set_meta("probe", "1").unwrap();
        let second = data_version(&reader).unwrap();
        assert_ne!(second, first);
        assert_eq!(data_version(&reader).unwrap(), second);
    }

    #[test]
    fn the_stamp_moves_with_a_write_that_has_not_left_the_wal() {
        let (_dir, db) = indexed(&[ROUTE_A]);
        let writer = Store::open(&db).unwrap();
        writer.set_meta("probe", "1").unwrap();
        let before = Stamp::of(&db);
        assert!(before.wal.is_some(), "the write must sit in the WAL");
        writer.set_meta("probe", "2").unwrap();
        assert_ne!(Stamp::of(&db), before);
    }

    /// On a file system with coarse timestamps a commit can leave both file marks as they were;
    /// the connection's data version alone must then reject the entry.
    #[test]
    fn a_commit_that_leaves_the_file_marks_alone_still_voids_the_entry() {
        let (_dir, db) = indexed(&[ROUTE_A]);
        let (cache, loads) = (SiblingCache::new(4), Cell::new(0));
        read(&cache, "s", &db, &loads).unwrap();
        let mut entry = cache.take("s", &db).unwrap();
        assert!(entry.is_current());

        Store::open(&db).unwrap().set_meta("probe", "1").unwrap();
        entry.stamp = Stamp::of(&db);
        assert!(!entry.is_current());
    }

    #[test]
    fn only_the_newest_siblings_are_kept() {
        let cache = SiblingCache::new(3);
        let loads = Cell::new(0);
        let dirs: Vec<_> = (0..4).map(|_| indexed(&[ROUTE_A])).collect();
        for (i, (_, db)) in dirs.iter().enumerate() {
            read(&cache, &format!("s{i}"), db, &loads).unwrap();
        }
        assert_eq!((cache.len(), loads.get()), (3, 4));
        read(&cache, "s3", &dirs[3].1, &loads).unwrap();
        assert_eq!(loads.get(), 4, "the newest is still cached");
        read(&cache, "s0", &dirs[0].1, &loads).unwrap();
        assert_eq!(loads.get(), 5, "the oldest was dropped");
        assert_eq!(cache.len(), 3);
    }

    #[test]
    fn a_failed_read_is_not_cached() {
        let (_dir, db) = indexed(&[ROUTE_A]);
        let cache = SiblingCache::new(4);
        let failed = cache.read("s", &db, |_| Err("locked".to_string()));
        assert_eq!(failed.err().as_deref(), Some("locked"));
        assert_eq!(cache.len(), 0);
        let loads = Cell::new(0);
        read(&cache, "s", &db, &loads).unwrap();
        assert_eq!((cache.len(), loads.get()), (1, 1));
    }

    #[test]
    fn the_same_index_under_two_names_is_two_entries() {
        let (_dir, db) = indexed(&[ROUTE_A]);
        let (cache, loads) = (SiblingCache::new(4), Cell::new(0));
        let (_, one) = read(&cache, "one", &db, &loads).unwrap();
        let (_, two) = read(&cache, "two", &db, &loads).unwrap();
        assert_eq!((one.name.as_str(), two.name.as_str()), ("one", "two"));
        assert_eq!(cache.len(), 2);
    }

    fn route_count(store: &Store) -> usize {
        store.list_routes(usize::MAX).unwrap().len()
    }

    #[test]
    fn a_lease_returns_the_cached_connection_and_the_next_read_is_still_a_hit() {
        let (_dir, db) = indexed(&[ROUTE_A]);
        let (cache, loads) = (SiblingCache::new(4), Cell::new(0));
        read(&cache, "s", &db, &loads).unwrap();
        {
            let lease = cache.lease("s", &db).unwrap();
            assert_eq!(route_count(lease.store()), 1);
            assert_eq!(cache.len(), 0, "the entry is on loan");
        }
        assert_eq!(cache.len(), 1);
        read(&cache, "s", &db, &loads).unwrap();
        assert_eq!(loads.get(), 1);
    }

    #[test]
    fn a_lease_after_the_sibling_was_indexed_again_sees_the_new_rows_and_voids_the_entry() {
        let (dir, db) = indexed(&[ROUTE_A]);
        let (cache, loads) = (SiblingCache::new(4), Cell::new(0));
        read(&cache, "s", &db, &loads).unwrap();
        write(dir.path(), &[ROUTE_B]);
        index(dir.path());
        {
            let lease = cache.lease("s", &db).unwrap();
            assert_eq!(route_count(lease.store()), 2);
        }
        assert_eq!(cache.len(), 0, "a stale entry is not put back");
        let (_, after) = read(&cache, "s", &db, &loads).unwrap();
        assert_eq!(
            (loads.get(), route_paths(&after)),
            (2, ["/a".to_string(), "/b".to_string()].to_vec())
        );
    }

    #[test]
    fn a_lease_on_a_sibling_never_read_opens_it_without_caching_it() {
        let (_dir, db) = indexed(&[ROUTE_A]);
        let cache = SiblingCache::new(4);
        {
            let lease = cache.lease("s", &db).unwrap();
            assert_eq!(route_count(lease.store()), 1);
        }
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn a_lease_on_a_missing_index_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let cache = SiblingCache::new(4);
        assert!(
            cache
                .lease("s", &dir.path().join("index.db"))
                .err()
                .is_some()
        );
    }

    fn index_without_plain_lookup(dir: &tempfile::TempDir, with_plain_index: bool) -> PathBuf {
        let db = dir.path().join("index.db");
        let store = Store::open(&db).unwrap();
        if !with_plain_index {
            store
                .connection()
                .execute_batch("DROP INDEX idx_hint_rows_dst;")
                .unwrap();
        }
        db
    }

    fn ready(_: &Store) -> Result<(SiblingState, RepoData), String> {
        Ok((SiblingState::Ready, RepoData::default()))
    }

    #[test]
    fn a_lease_without_a_cached_entry_asks_the_index_itself() {
        for with in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let db = index_without_plain_lookup(&dir, with);
            let cache = SiblingCache::new(4);
            let lease = cache.lease("s", &db).unwrap();
            assert_eq!(lease.has_plain_index(), Ok(with));
        }
    }

    #[test]
    fn a_cached_entry_remembers_whether_its_index_has_the_plain_lookup() {
        for with in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let db = index_without_plain_lookup(&dir, with);
            let cache = SiblingCache::new(4);
            cache.read("s", &db, ready).unwrap();
            let lease = cache.lease("s", &db).unwrap();
            assert!(lease.cached.is_some(), "served from the cache");
            assert_eq!(lease.has_plain_index(), Ok(with));
        }
    }
}
