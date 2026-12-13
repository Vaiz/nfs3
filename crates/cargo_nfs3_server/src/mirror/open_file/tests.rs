use super::*;

#[cfg(unix)]
#[test]
fn platform_opens_do_not_wait_for_fifo_peers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::task::spawn_blocking(move || {
                drop(platform::open_read_file(&path).unwrap());
                assert_eq!(
                    platform::open_for_create(&path).unwrap_err().kind(),
                    ErrorKind::AlreadyExists
                );
                let metadata = std::fs::symlink_metadata(&path).unwrap();
                assert!(
                    platform::open_regular_write_file(&path, &metadata)
                        .unwrap()
                        .is_none()
                );
            }),
        )
        .await
    });
    runtime.shutdown_background();
    result.expect("opening a FIFO timed out").unwrap();
}

#[tokio::test]
async fn concurrent_reads_preserve_offsets_and_eof() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"abcdef").unwrap();
    let FileOpen::Opened(OpenedRead { file, .. }) =
        OpenFile::open_and_read_blocking(path, 0, 0).unwrap()
    else {
        panic!("expected a regular file");
    };
    assert!(file.is_cacheable());

    let other = file.clone();
    let (first, second) = tokio::join!(
        tokio::task::spawn_blocking(move || other.read_if_same_blocking(1, 2)),
        tokio::task::spawn_blocking({
            let file = file.clone();
            move || file.read_if_same_blocking(4, 9)
        }),
    );
    let ReadOutcome::Read(first) = first.unwrap().unwrap() else {
        panic!("expected the descriptor to remain valid");
    };
    let ReadOutcome::Read(second) = second.unwrap().unwrap() else {
        panic!("expected the descriptor to remain valid");
    };
    assert_eq!((first.data, first.eof), (Bytes::from_static(b"bc"), false));
    assert_eq!((second.data, second.eof), (Bytes::from_static(b"ef"), true));
    for (offset, count, eof) in [(5, 0, false), (6, 0, true), (u64::MAX, 1, true)] {
        let ReadOutcome::Read(chunk) = file.read_if_same_blocking(offset, count).unwrap() else {
            panic!("expected the descriptor to remain valid");
        };
        assert_eq!((chunk.data, chunk.eof), (Bytes::new(), eof));
    }
}

#[test]
fn directories_are_not_readable_as_files() {
    let dir = tempfile::tempdir().unwrap();
    let error = OpenFile::open_and_read_blocking(dir.path().to_path_buf(), 0, 1).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::IsADirectory);
}

#[cfg(unix)]
#[test]
fn write_open_rejects_symlink_to_original_inode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"original").unwrap();
    let link_meta = std::fs::symlink_metadata(&path).unwrap();
    std::fs::rename(&path, dir.path().join("original")).unwrap();
    std::os::unix::fs::symlink("original", &path).unwrap();

    assert!(
        platform::open_regular_write_file(&path, &link_meta)
            .unwrap()
            .is_none()
    );
}

#[test]
fn write_rejects_descriptor_after_sync_failure_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"file").unwrap();
    let FileOpen::Opened(file) = OpenFile::open_write_blocking(path.clone()).unwrap() else {
        panic!("expected a writable descriptor");
    };
    file.0.sync_failed.store(true, Ordering::Release);

    let error = file
        .write_blocking(0, b"data", WriteSync::Deferred)
        .unwrap_err();
    assert_eq!(error.to_string(), "cached file previously failed to sync");
    assert_eq!(std::fs::read(path).unwrap(), b"file");
}

#[test]
fn writable_descriptor_refreshes_identity_after_positional_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"abcd").unwrap();
    let FileOpen::Opened(file) = OpenFile::open_write_blocking(path).unwrap() else {
        panic!("expected a writable descriptor");
    };

    assert_eq!(
        file.write_blocking(4, b"xy", WriteSync::Durable)
            .unwrap()
            .len(),
        6
    );
    let WriteOutcome::Written(metadata) = file
        .write_if_same_blocking(1, b"xy", WriteSync::Durable)
        .unwrap()
    else {
        panic!("expected the descriptor to remain valid after writing");
    };
    assert_eq!(metadata.len(), 6);
    let ReadOutcome::Read(chunk) = file.read_if_same_blocking(0, 6).unwrap() else {
        panic!("expected the descriptor to remain valid for reads");
    };
    assert_eq!(
        (chunk.data, chunk.eof),
        (Bytes::from_static(b"axydxy"), true)
    );
}

#[test]
fn cached_write_rejects_descriptor_after_sync_failure_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"file").unwrap();
    let FileOpen::Opened(file) = OpenFile::open_write_blocking(path.clone()).unwrap() else {
        panic!("expected a writable descriptor");
    };
    file.write_blocking(0, b"file", WriteSync::Durable).unwrap();
    file.0.sync_failed.store(true, Ordering::Release);

    assert!(matches!(
        file.write_if_same_blocking(0, b"data", WriteSync::Deferred)
            .unwrap(),
        WriteOutcome::Stale
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"file");
    let error = file.begin_sync().run().unwrap_err();
    assert_eq!(error.to_string(), "cached file previously failed to sync");
}

#[tokio::test]
async fn writes_can_stage_and_covered_writes_can_finish_during_sync() {
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"0000").unwrap();
    let FileOpen::Opened(file) = OpenFile::open_write_blocking(path.clone()).unwrap() else {
        panic!("expected a writable descriptor");
    };
    file.write_blocking(0, b"0000", WriteSync::Durable).unwrap();
    file.0.sync_state.lock().unwrap().in_progress = true;

    let covered = file.clone();
    let covered = tokio::task::spawn_blocking(move || covered.sync(SyncTarget::Write(1)));
    let [left, right] = [(0, b"12"), (2, b"34")].map(|(offset, data)| {
        let file = file.clone();
        tokio::task::spawn_blocking(move || {
            file.write_if_same_blocking(offset, data, WriteSync::Durable)
        })
    });
    let release_sync = async {
        let completed = tokio::time::timeout(Duration::from_secs(5), async {
            let covered = covered.await;
            while file.0.write_seq.load(Ordering::Acquire) < 3 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            covered
        })
        .await;
        file.0.sync_state.lock().unwrap().in_progress = false;
        file.0.sync_done.notify_all();
        completed
    };
    let (first, second, completed) = tokio::join!(left, right, release_sync);
    completed
        .expect("covered writes should finish and new writes should stage during sync")
        .unwrap()
        .unwrap();
    assert!(matches!(first.unwrap().unwrap(), WriteOutcome::Written(_)));
    assert!(matches!(second.unwrap().unwrap(), WriteOutcome::Written(_)));
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, 3);
    assert_eq!(std::fs::read(path).unwrap(), b"1234");
}

#[test]
fn sync_covers_all_completed_writes_but_skips_already_covered_sequences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"000").unwrap();
    let FileOpen::Opened(file) = OpenFile::open_write_blocking(path).unwrap() else {
        panic!("expected a writable descriptor");
    };
    let stage = |offset, data: &[u8]| {
        let mut identity = file.0.identity.write().unwrap();
        file.write_and_refresh(offset, data, &mut identity)
            .unwrap()
            .seq
    };

    let first = stage(0, b"1");
    let second = stage(1, b"2");
    file.sync(SyncTarget::Write(first)).unwrap();
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, second);

    let third = stage(2, b"3");
    file.sync(SyncTarget::Write(second)).unwrap();
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, second);

    file.sync(SyncTarget::Write(third)).unwrap();
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, third);
}

#[test]
fn deferred_write_waits_for_commit_to_sync() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"old").unwrap();
    let FileOpen::Opened(file) = OpenFile::open_write_blocking(path.clone()).unwrap() else {
        panic!("expected a writable descriptor");
    };
    file.write_blocking(0, b"new", WriteSync::Deferred).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
    assert_eq!(file.0.started_epoch.load(Ordering::Acquire), 0);

    file.clone().begin_sync().run().unwrap();
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, 1);
    file.fail_next_sync();
    assert_eq!(
        file.clone().begin_sync().run().unwrap_err().kind(),
        ErrorKind::StorageFull
    );
    assert_eq!(
        file.begin_sync().run().unwrap_err().kind(),
        ErrorKind::Other
    );
}

#[tokio::test]
async fn concurrent_commits_share_a_follow_up_sync_not_the_in_flight_sync() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, []).unwrap();
    let FileOpen::Opened(file) = OpenFile::open_write_blocking(path).unwrap() else {
        panic!("expected a writable descriptor");
    };
    file.0.sync_state.lock().unwrap().in_progress = true;
    file.0.started_epoch.store(1, Ordering::Release);

    let first = file.clone().begin_sync();
    let second = file.clone().begin_sync();
    let first = tokio::task::spawn_blocking(move || first.run());
    let second = tokio::task::spawn_blocking(move || second.run());
    let previous_epoch = {
        let mut state = file.0.sync_state.lock().unwrap();
        state.completed_epoch = 1;
        state.in_progress = false;
        state.completed_epoch
    };
    file.0.sync_done.notify_all();

    let (first, second) = tokio::join!(first, second);
    first.unwrap().unwrap();
    second.unwrap().unwrap();
    assert_eq!(
        file.0.sync_state.lock().unwrap().completed_epoch,
        previous_epoch + 1
    );
}

#[cfg(unix)]
#[test]
fn cached_descriptor_is_stale_after_permission_change() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"file").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let FileOpen::Opened(OpenedRead { file, .. }) =
        OpenFile::open_and_read_blocking(path.clone(), 0, 0).unwrap()
    else {
        panic!("expected a regular file");
    };
    assert!(matches!(
        file.read_if_same_blocking(0, 4).unwrap(),
        ReadOutcome::Read(_)
    ));

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(
        file.read_if_same_blocking(0, 4).unwrap(),
        ReadOutcome::Stale
    ));
}

#[cfg(unix)]
#[test]
fn symlinks_are_readable_but_not_cacheable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("target"), b"file").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink("target", &link).unwrap();
    let FileOpen::Opened(OpenedRead { file, chunk }) =
        OpenFile::open_and_read_blocking(link, 0, 4).unwrap()
    else {
        panic!("expected a regular file through the symlink");
    };
    assert!(!file.is_cacheable());
    assert_eq!((chunk.data, chunk.eof), (Bytes::from_static(b"file"), true));
}
