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
    for valid in ["foo", ".hidden"] {
        let name = OsStr::new(valid);
        assert!(
            matches!(LookupName::parse(name), Some(LookupName::Normal(entry)) if AsRef::<OsStr>::as_ref(&entry) == name)
        );
    }
}

#[test]
fn rejects_windows_aliases_only_on_windows() {
    for name in [
        r"foo\bar", "C:foo", "foo:bar", "...", "foo.", "foo ", "CON", "nul.txt", "PrN.txt", "aux",
        "coM1.txt", "COM9", "LpT1", "LPT9.txt",
    ] {
        assert!(!is_valid_windows_name(name.as_bytes()), "{name:?}");
        assert_eq!(EntryName::new(OsStr::new(name)).is_none(), cfg!(windows));
    }
    for name in ["COM0", "LPT10", "console.txt", ".hidden", "a..b", "a b"] {
        assert!(is_valid_windows_name(name.as_bytes()), "{name:?}");
    }
}

#[test]
fn resolves_nested_hits_and_relative_handles() {
    let root_path = PathBuf::from("export");
    let cache = SymbolsCache::new(root_path.clone());
    let root = cache.resolve(SymbolsCache::ROOT_ID).expect("known root");
    let dir_name = EntryName::new(OsStr::new("dir")).expect("valid component");
    let dir = cache
        .resolve(cache.get_or_insert(&root, dir_name))
        .expect("known directory");
    let file_name = EntryName::new(OsStr::new("file")).expect("valid component");
    let file = cache.get_or_insert(&dir, file_name);
    assert_eq!(root.path(), root_path);
    assert_eq!(
        cache.resolve(file).map(ResolvedPath::into_path),
        Some(root_path.join("dir").join("file"))
    );
    for invalid in [0, u64::MAX] {
        assert!(cache.resolve(FileHandleU64::new(invalid)).is_none());
    }

    thread::scope(|scope| {
        let state = cache.state.read().expect("lock is poisoned");
        let (finished, completion) = mpsc::channel();
        let cache = &cache;
        let dir = &dir;
        scope.spawn(move || {
            assert!(matches!(cache.lookup(dir.id(), LookupName::Normal(file_name)), Some(HandleLookup::Hit(id)) if id == file));
            assert_eq!(cache.get_or_insert(dir, file_name), file);
            finished.send(()).expect("receiver still connected");
        });
        // Release the guard even on timeout so a regression cannot hang the test.
        let completed_under_read_lock = completion.recv_timeout(Duration::from_secs(5));
        drop(state);
        completed_under_read_lock.expect("hits must complete while another reader holds the lock");
    });

    for (id, name, expected, path) in [
        (
            dir.id(),
            LookupName::CurDir,
            dir.id(),
            root_path.join("dir"),
        ),
        (
            dir.id(),
            LookupName::ParentDir,
            root.id(),
            root_path.join("dir"),
        ),
        (root.id(), LookupName::ParentDir, root.id(), root_path),
    ] {
        let Some(HandleLookup::Relative { dir, target }) = cache.lookup(id, name) else {
            panic!("expected a relative lookup");
        };
        assert_eq!(target, expected);
        assert_eq!(dir.path(), path);
    }
}

#[test]
fn ancestor_paths_exclude_root_and_leaf_at_every_depth() {
    let root = PathBuf::from("trusted").join("export");
    let cache = SymbolsCache::new(root.clone());
    let mut resolved = cache.resolve(SymbolsCache::ROOT_ID).unwrap();
    assert_eq!(
        resolved.ancestors_below_root().collect::<Vec<_>>(),
        Vec::<&Path>::new()
    );
    let mut path = root;
    let mut expected = Vec::new();
    for component in ["first", "second", "third"] {
        let name = EntryName::new(OsStr::new(component)).unwrap();
        let Some(HandleLookup::Miss { candidate, slot }) =
            cache.lookup(resolved.id(), LookupName::Normal(name))
        else {
            panic!("expected an unregistered component");
        };
        path.push(component);
        assert_eq!(candidate.path(), path);
        assert_eq!(
            candidate.ancestors_below_root().collect::<Vec<_>>(),
            expected
        );
        resolved = cache.resolve(slot.insert()).unwrap();
        assert_eq!(
            resolved.ancestors_below_root().collect::<Vec<_>>(),
            expected
        );
        expected.push(path.clone());
    }
}

#[test]
fn concurrent_registration_deduplicates_handles_and_symbols() {
    let cache = SymbolsCache::new(PathBuf::from("export"));
    let root = cache.resolve(SymbolsCache::ROOT_ID).expect("known root");
    let name = EntryName::new(OsStr::new("child")).expect("valid component");
    let Some(HandleLookup::Miss {
        candidate,
        slot: first,
    }) = cache.lookup(root.id(), LookupName::Normal(name))
    else {
        panic!("expected a miss");
    };
    let Some(HandleLookup::Miss { slot: second, .. }) =
        cache.lookup(root.id(), LookupName::Normal(name))
    else {
        panic!("expected another miss without inserting");
    };
    assert_eq!(candidate.path(), Path::new("export").join("child"));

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
        let observed = cache.get_or_insert(&root, name);
        assert_eq!(first.join().expect("first worker panicked"), observed);
        assert_eq!(second.join().expect("second worker panicked"), observed);
    });
    let state = cache.state.read().expect("lock is poisoned");
    assert_eq!(state.entries.len(), 2);
    assert_eq!(state.children.len(), 1);
    assert_eq!(state.symbols.len(), 1);
}
