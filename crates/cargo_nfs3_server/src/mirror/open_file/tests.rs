use super::*;

#[tokio::test]
async fn concurrent_reads_preserve_offsets_and_eof() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"abcdef").unwrap();
    let file = OpenFile::open_read(path).await.unwrap();
    assert!(file.is_cacheable());

    let (first, second) = tokio::join!(file.read(1, 2), file.read(4, 9));
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!((first.data, first.eof), (Bytes::from_static(b"bc"), false));
    assert_eq!((second.data, second.eof), (Bytes::from_static(b"ef"), true));
    for (offset, count, eof) in [(5, 0, false), (6, 0, true), (u64::MAX, 1, true)] {
        let chunk = file.read(offset, count).await.unwrap();
        assert_eq!((chunk.data, chunk.eof), (Bytes::new(), eof));
    }
}

#[tokio::test]
async fn directories_are_not_readable_as_files() {
    let dir = tempfile::tempdir().unwrap();
    let error = OpenFile::open_read(dir.path().to_owned())
        .await
        .unwrap_err();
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

#[tokio::test]
async fn write_rejects_descriptor_after_sync_failure_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"file").unwrap();
    let WriteOpen::Opened(file) = OpenFile::open_write(path.clone()).await.unwrap() else {
        panic!("expected a writable descriptor");
    };
    file.0.sync_failed.store(true, Ordering::Release);

    let error = file
        .write(0, &Bytes::from_static(b"data"))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "cached file previously failed to sync");
    assert_eq!(std::fs::read(path).unwrap(), b"file");
}

#[tokio::test]
async fn writable_descriptor_refreshes_identity_after_positional_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"abcd").unwrap();
    let WriteOpen::Opened(file) = OpenFile::open_write(path).await.unwrap() else {
        panic!("expected a writable descriptor");
    };

    let content = Bytes::from_static(b"xy");
    assert_eq!(file.write(4, &content).await.unwrap().len(), 6);
    let WriteOutcome::Written(metadata) = file.write_if_same(1, &content).await.unwrap() else {
        panic!("expected the descriptor to remain valid after writing");
    };
    assert_eq!(metadata.len(), 6);
    let ReadOutcome::Read(chunk) = file.read_if_same(0, 6).await.unwrap() else {
        panic!("expected the descriptor to remain valid for reads");
    };
    assert_eq!(
        (chunk.data, chunk.eof),
        (Bytes::from_static(b"axydxy"), true)
    );
}

#[tokio::test]
async fn cached_write_rejects_descriptor_after_sync_failure_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"file").unwrap();
    let WriteOpen::Opened(file) = OpenFile::open_write(path.clone()).await.unwrap() else {
        panic!("expected a writable descriptor");
    };
    file.write(0, &Bytes::from_static(b"file")).await.unwrap();
    file.0.sync_failed.store(true, Ordering::Release);

    assert!(matches!(
        file.write_if_same(0, &Bytes::from_static(b"data"))
            .await
            .unwrap(),
        WriteOutcome::Stale
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"file");
    let error = file.sync(1).unwrap_err();
    assert_eq!(error.to_string(), "cached file previously failed to sync");
}

#[tokio::test]
async fn writes_can_stage_and_covered_writes_can_finish_during_sync() {
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"0000").unwrap();
    let WriteOpen::Opened(file) = OpenFile::open_write(path.clone()).await.unwrap() else {
        panic!("expected a writable descriptor");
    };
    let left = Bytes::from_static(b"12");
    let right = Bytes::from_static(b"34");
    file.write(0, &Bytes::from_static(b"0000")).await.unwrap();
    file.0.sync_state.lock().unwrap().in_progress = true;

    let covered = file.clone();
    let covered = tokio::task::spawn_blocking(move || covered.sync(1));
    let writes =
        async { tokio::join!(file.write_if_same(0, &left), file.write_if_same(2, &right)) };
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
    let ((first, second), completed) = tokio::join!(writes, release_sync);
    completed
        .expect("covered writes should finish and new writes should stage during sync")
        .unwrap()
        .unwrap();
    assert!(matches!(first.unwrap(), WriteOutcome::Written(_)));
    assert!(matches!(second.unwrap(), WriteOutcome::Written(_)));
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, 3);
    assert_eq!(std::fs::read(path).unwrap(), b"1234");
}

#[tokio::test]
async fn sync_covers_all_completed_writes_but_skips_already_covered_sequences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"000").unwrap();
    let WriteOpen::Opened(file) = OpenFile::open_write(path).await.unwrap() else {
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
    file.sync(first).unwrap();
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, second);

    let third = stage(2, b"3");
    file.sync(second).unwrap();
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, second);

    file.sync(third).unwrap();
    assert_eq!(file.0.sync_state.lock().unwrap().synced_seq, third);
}

#[cfg(unix)]
#[tokio::test]
async fn cached_descriptor_is_stale_after_permission_change() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"file").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let file = OpenFile::open_read(path.clone()).await.unwrap();
    assert!(matches!(
        file.read_if_same(0, 4).await.unwrap(),
        ReadOutcome::Read(_)
    ));

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(
        file.read_if_same(0, 4).await.unwrap(),
        ReadOutcome::Stale
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_readable_but_not_cacheable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("target"), b"file").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink("target", &link).unwrap();
    let file = OpenFile::open_read(link).await.unwrap();
    assert!(!file.is_cacheable());
    let chunk = file.read(0, 4).await.unwrap();
    assert_eq!((chunk.data, chunk.eof), (Bytes::from_static(b"file"), true));
}
