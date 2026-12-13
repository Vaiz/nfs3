use std::sync::{Barrier, mpsc};
use std::thread;
use std::time::Duration;

use super::*;

#[test]
fn parses_single_components_and_relative_lookups() {
    for invalid in ["", "foo/", "foo/.", "a/b", "/etc/passwd", "foo\0bar"] {
        assert_eq!(EntryName::new(OsStr::new(invalid)), None, "{invalid:?}");
        assert!(LookupName::parse(OsStr::new(invalid)).is_none());
    }
    for relative in [".", ".."] {
        assert_eq!(EntryName::new(OsStr::new(relative)), None);
    }
    assert!(matches!(
        LookupName::parse(OsStr::new(".")),
        Some(LookupName::CurDir)
    ));
    assert!(matches!(
        LookupName::parse(OsStr::new("..")),
        Some(LookupName::ParentDir)
    ));
    for valid in ["foo", ".hidden", "..."] {
        let name = OsStr::new(valid);
        assert!(
            matches!(LookupName::parse(name), Some(LookupName::Normal(entry)) if AsRef::<OsStr>::as_ref(&entry) == name)
        );
    }
}

#[test]
fn handles_platform_specific_separators() {
    for name in [r"foo\bar", "C:foo", "foo:bar"] {
        assert_eq!(EntryName::new(OsStr::new(name)).is_none(), cfg!(windows));
    }
}

#[test]
fn resolves_nested_hits_and_relative_handles() {
    let root_path = PathBuf::from("export");
    let cache = SymbolsCache::new(root_path.clone());
    let root = SymbolsCache::ROOT_ID;
    let dir_name = EntryName::new(OsStr::new("dir")).expect("valid component");
    let dir = cache.get_or_insert(root, dir_name).expect("known root");
    let file_name = EntryName::new(OsStr::new("file")).expect("valid component");
    let file = cache
        .get_or_insert(dir, file_name)
        .expect("known directory");
    assert_eq!(cache.path(root).as_deref(), Some(root_path.as_path()));
    assert_eq!(cache.path(file), Some(root_path.join("dir").join("file")));
    for invalid in [0, u64::MAX] {
        assert_eq!(cache.path(FileHandleU64::new(invalid)), None);
    }

    thread::scope(|scope| {
        let state = cache.state.read().expect("lock is poisoned");
        let (finished, completion) = mpsc::channel();
        let cache = &cache;
        scope.spawn(move || {
            assert!(matches!(cache.lookup(dir, LookupName::Normal(file_name)), Some(HandleLookup::Hit(id)) if id == file));
            assert_eq!(cache.get_or_insert(dir, file_name), Some(file));
            finished.send(()).expect("receiver still connected");
        });
        // Release the guard even on timeout so a regression cannot hang the test.
        let completed_under_read_lock = completion.recv_timeout(Duration::from_secs(5));
        drop(state);
        completed_under_read_lock.expect("hits must complete while another reader holds the lock");
    });

    for (id, name, expected, path) in [
        (dir, LookupName::CurDir, dir, root_path.join("dir")),
        (dir, LookupName::ParentDir, root, root_path.join("dir")),
        (root, LookupName::ParentDir, root, root_path),
    ] {
        let Some(HandleLookup::Relative { dir_path, target }) = cache.lookup(id, name) else {
            panic!("expected a relative lookup");
        };
        assert_eq!(target, expected);
        assert_eq!(dir_path, path);
    }
}

#[test]
fn concurrent_registration_deduplicates_handles_and_symbols() {
    let cache = SymbolsCache::new(PathBuf::from("export"));
    let root = SymbolsCache::ROOT_ID;
    let name = EntryName::new(OsStr::new("child")).expect("valid component");
    let Some(HandleLookup::Miss(first)) = cache.lookup(root, LookupName::Normal(name)) else {
        panic!("expected a miss");
    };
    let Some(HandleLookup::Miss(second)) = cache.lookup(root, LookupName::Normal(name)) else {
        panic!("expected another miss without inserting");
    };
    assert_eq!(first.path(), Path::new("export").join("child"));

    let start = Barrier::new(3);
    thread::scope(|scope| {
        let first = scope.spawn(|| {
            start.wait();
            first.insert()
        });
        let second = scope.spawn(|| {
            start.wait();
            second.insert()
        });
        start.wait();
        let observed = cache.get_or_insert(root, name).expect("known root");
        assert_eq!(first.join().expect("first worker panicked"), observed);
        assert_eq!(second.join().expect("second worker panicked"), observed);
    });
    let state = cache.state.read().expect("lock is poisoned");
    assert_eq!(state.entries.len(), 2);
    assert_eq!(state.children.len(), 1);
    assert_eq!(state.symbols.len(), 1);
}
