use std::collections::HashSet;

use nfs3_server::vfs::{NextResult, ReadDirIterator, ReadDirPlusIterator};
use tempfile::tempdir;
use tokio::fs;

use super::open_file::OpenFile;
use super::*;

async fn create_test_fs_with_files(files: &[&str]) -> (tempfile::TempDir, Fs, FileHandleU64) {
    let temp_dir = tempdir().expect("failed to create temp directory");
    let root_path = temp_dir.path().to_path_buf();

    for file in files {
        fs::write(root_path.join(file), "content")
            .await
            .expect("failed to write test file");
    }
    let fs = Fs::new(&root_path);
    let root_handle = fs.root_dir();
    (temp_dir, fs, root_handle)
}

#[tokio::test]
async fn missing_lookup_does_not_populate_cache() {
    let (_dir, fs, root) = create_test_fs_with_files(&[]).await;
    let missing = filename3::from(b"missing".as_slice());
    assert_eq!(
        fs.lookup(&root, &missing).await,
        Err(nfsstat3::NFS3ERR_NOENT)
    );
    assert!(fs.cache.is_empty());
}

#[tokio::test]
async fn readlink_distinguishes_non_symlinks_from_missing_entries() {
    let (dir, mirror, root) = create_test_fs_with_files(&["file"]).await;
    let file = filename3::from(b"file".as_slice());
    let id = mirror.lookup(&root, &file).await.unwrap();
    assert_eq!(
        mirror.readlink(&id).await.err(),
        Some(nfsstat3::NFS3ERR_INVAL)
    );
    fs::remove_file(dir.path().join("file")).await.unwrap();
    assert_eq!(
        mirror.readlink(&id).await.err(),
        Some(nfsstat3::NFS3ERR_NOENT)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn creates_and_cold_looks_up_dangling_symlinks() {
    let (dir, fs, root) = create_test_fs_with_files(&[]).await;
    let link = filename3::from(b"link".as_slice());
    let target = nfspath3::from(b"absent".as_slice());
    let (id, _) = fs
        .symlink(&root, &link, &target, &sattr3::default())
        .await
        .expect("create dangling symlink");
    assert_eq!(fs.lookup(&root, &link).await, Ok(id));

    let cold = Fs::new(dir.path());
    let cold_id = cold
        .lookup(&cold.root_dir(), &link)
        .await
        .expect("look up dangling symlink without cached handle");
    assert_eq!(
        cold.readlink(&cold_id)
            .await
            .expect("read dangling symlink")
            .as_ref(),
        target.as_ref()
    );
}

#[tokio::test]
async fn lookup_relative_names_requires_an_existing_directory() {
    let (dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let dot = filename3::from(b".".as_slice());
    let dotdot = filename3::from(b"..".as_slice());
    let child = filename3::from(b"child".as_slice());
    let subdir = filename3::from(b"subdir".as_slice());
    let (subdir_id, _) = fs
        .mkdir(&root, &subdir, sattr3::default())
        .await
        .expect("create subdir");
    assert_eq!(fs.lookup(&subdir_id, &dot).await, Ok(subdir_id));
    assert_eq!(fs.lookup(&subdir_id, &dotdot).await, Ok(root));
    assert_eq!(fs.lookup(&root, &dotdot).await, Ok(root));

    let file = fs
        .lookup(&root, &filename3::from(b"file".as_slice()))
        .await
        .expect("lookup file");
    for name in [&dot, &dotdot, &child] {
        assert_eq!(fs.lookup(&file, name).await, Err(nfsstat3::NFS3ERR_NOTDIR));
    }

    fs::remove_dir(dir.path().join("subdir"))
        .await
        .expect("remove subdir");
    for name in [&dot, &child] {
        assert_eq!(
            fs.lookup(&subdir_id, name).await,
            Err(nfsstat3::NFS3ERR_BADHANDLE)
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn lookup_does_not_follow_directory_symlink_as_parent() {
    let (dir, fs, root) = create_test_fs_with_files(&[]).await;
    fs::create_dir(dir.path().join("real"))
        .await
        .expect("create target directory");
    fs::write(dir.path().join("real/child"), b"content")
        .await
        .expect("create target child");
    fs::symlink("real", dir.path().join("link"))
        .await
        .expect("create directory symlink");
    let id = fs
        .lookup(&root, &filename3::from(b"link".as_slice()))
        .await
        .expect("lookup directory symlink");
    for name in [b".".as_slice(), b"child"] {
        assert_eq!(
            fs.lookup(&id, &filename3::from(name)).await,
            Err(nfsstat3::NFS3ERR_NOTDIR)
        );
    }
}

#[cfg(unix)]
async fn assert_mutations_reject_non_directory(
    fs: &Fs,
    root: FileHandleU64,
    dir: FileHandleU64,
    status: nfsstat3,
) {
    let child = filename3::from(b"child".as_slice());
    let other = filename3::from(b"other".as_slice());
    let target = nfspath3::from(b"target".as_slice());
    let attr = sattr3::default();
    let expected = Some(status);

    assert_eq!(fs.create(&dir, &child, attr.clone()).await.err(), expected);
    assert_eq!(
        fs.create_exclusive(&dir, &child, createverf3::default())
            .await
            .err(),
        expected
    );
    assert_eq!(fs.mkdir(&dir, &child, attr.clone()).await.err(), expected);
    assert_eq!(fs.remove(&dir, &child).await.err(), expected);
    assert_eq!(fs.rename(&dir, &child, &root, &other).await.err(), expected);
    assert_eq!(fs.rename(&root, &other, &dir, &child).await.err(), expected);
    assert_eq!(fs.rename(&dir, &child, &dir, &child).await.err(), expected);
    assert_eq!(
        fs.symlink(&dir, &child, &target, &attr).await.err(),
        expected
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mutations_reject_symlink_directory_handles() {
    let (dir, mirror, root) = create_test_fs_with_files(&["other"]).await;
    let target = dir.path().join("target");
    fs::create_dir(&target).await.unwrap();
    fs::symlink("target", dir.path().join("link"))
        .await
        .unwrap();
    let link = filename3::from(b"link".as_slice());
    let link_id = mirror.lookup(&root, &link).await.unwrap();

    assert_mutations_reject_non_directory(&mirror, root, link_id, nfsstat3::NFS3ERR_NOTDIR).await;

    assert!(
        fs::read_dir(target)
            .await
            .unwrap()
            .next_entry()
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fs::read(dir.path().join("other")).await.unwrap(),
        b"content"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn nested_parent_checks_reject_symlinks_and_discard_parked_cursors() {
    let (dir, mirror, root) = create_test_fs_with_files(&["other"]).await;
    let parent = dir.path().join("top/real");
    let subdir = parent.join("sub");
    fs::create_dir_all(&subdir).await.unwrap();
    fs::write(subdir.join("file"), b"content").await.unwrap();
    fs::write(subdir.join("second"), b"").await.unwrap();
    let top = filename3::from(b"top".as_slice());
    let real = filename3::from(b"real".as_slice());
    let sub = filename3::from(b"sub".as_slice());
    let file = filename3::from(b"file".as_slice());
    let top_id = mirror.lookup(&root, &top).await.unwrap();
    let real_id = mirror.lookup(&top_id, &real).await.unwrap();
    let sub_id = mirror.lookup(&real_id, &sub).await.unwrap();
    let file_id = mirror.lookup(&sub_id, &file).await.unwrap();
    let cookie = park_readdir_page(&mirror, sub_id).await;
    let mut plus = mirror.readdirplus(&sub_id, 0).await.unwrap();
    let NextResult::Ok(entry) = plus.next().await else {
        panic!("expected first READDIRPLUS entry");
    };
    let plus_cookie = entry.cookie;
    drop(plus);
    let mut active = mirror.readdir(&sub_id, 0).await.unwrap();
    let NextResult::Ok(entry) = active.next().await else {
        panic!("expected first active READDIR entry");
    };
    let active_cookie = entry.cookie;

    let outside = tempdir().unwrap();
    let outside_sub = outside.path().join("sub");
    let outside_file = outside_sub.join("file");
    fs::create_dir_all(&outside_sub).await.unwrap();
    fs::write(&outside_file, b"outside-secret").await.unwrap();
    fs::write(outside_sub.join("second"), b"").await.unwrap();
    let outside_before = fs::metadata(&outside_file).await.unwrap();

    let saved = filename3::from(b"saved".as_slice());
    let target = nfspath3::from(outside.path().as_os_str().as_encoded_bytes());
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        mirror
            .rename(&top_id, &real, &top_id, &saved)
            .await
            .unwrap();
        mirror
            .symlink(&top_id, &real, &target, &sattr3::default())
            .await
            .unwrap();
    })
    .await
    .expect("an idle iterator must not block namespace mutations");

    assert!(matches!(
        active.next().await,
        NextResult::Err(nfsstat3::NFS3ERR_STALE)
    ));
    drop(active);
    let stale = Some(nfsstat3::NFS3ERR_STALE);
    assert_mutations_reject_non_directory(&mirror, root, sub_id, nfsstat3::NFS3ERR_STALE).await;
    let missing = filename3::from(b"uncached".as_slice());
    let dot = filename3::from(b".".as_slice());
    for name in [&dot, &missing] {
        assert_eq!(mirror.lookup(&sub_id, name).await.err(), stale);
    }
    assert_eq!(mirror.lookup(&sub_id, &file).await, Ok(file_id));
    for cookie in [0, cookie] {
        assert_eq!(mirror.readdir(&sub_id, cookie).await.err(), stale);
    }
    for cookie in [0, plus_cookie] {
        assert_eq!(mirror.readdirplus(&sub_id, cookie).await.err(), stale);
    }

    assert_file_operations_reject_stale_handle(&mirror, file_id).await;
    assert_outside_tree_unchanged(&outside_sub, &outside_file, &outside_before).await;
    assert_eq!(
        fs::read(dir.path().join("top/saved/sub/file"))
            .await
            .unwrap(),
        b"content"
    );

    mirror.remove(&top_id, &real).await.unwrap();
    mirror
        .rename(&top_id, &saved, &top_id, &real)
        .await
        .unwrap();
    let bad_cookie = Some(nfsstat3::NFS3ERR_BAD_COOKIE);
    assert_eq!(mirror.readdir(&sub_id, cookie).await.err(), bad_cookie);
    assert_eq!(
        mirror.readdir(&sub_id, active_cookie).await.err(),
        bad_cookie
    );
    assert_eq!(
        mirror.readdirplus(&sub_id, plus_cookie).await.err(),
        bad_cookie
    );
}

#[cfg(unix)]
async fn assert_outside_tree_unchanged(
    outside_sub: &std::path::Path,
    outside_file: &std::path::Path,
    before: &std::fs::Metadata,
) {
    let mut entries = Vec::new();
    let mut read_dir = fs::read_dir(outside_sub).await.unwrap();
    while let Some(entry) = read_dir.next_entry().await.unwrap() {
        entries.push(entry.file_name());
    }
    entries.sort();
    assert_eq!(
        entries,
        vec![
            std::ffi::OsString::from("file"),
            std::ffi::OsString::from("second"),
        ]
    );
    let after = fs::metadata(outside_file).await.unwrap();
    assert_eq!(fs::read(outside_file).await.unwrap(), b"outside-secret");
    assert_eq!(after.permissions(), before.permissions());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
}

#[cfg(unix)]
async fn assert_file_operations_reject_stale_handle(mirror: &Fs, file_id: FileHandleU64) {
    let stale = Some(nfsstat3::NFS3ERR_STALE);
    assert_eq!(mirror.getattr(&file_id).await.err(), stale);
    assert_eq!(
        mirror
            .setattr(
                &file_id,
                sattr3 {
                    mode: set_mode3::Some(0o600),
                    size: set_size3::Some(0),
                    ..sattr3::default()
                },
            )
            .await
            .err(),
        stale
    );
    assert_eq!(mirror.readlink(&file_id).await.err(), stale);
    assert_eq!(mirror.read(&file_id, 0, 7).await.err(), stale);
    assert_eq!(
        mirror
            .write(
                &file_id,
                0,
                Bytes::from_static(b"changed"),
                stable_how::UNSTABLE,
            )
            .await
            .err(),
        stale
    );
    assert_eq!(mirror.commit(&file_id, 0, 0).await.err(), stale);
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_attributes_never_apply_to_the_target() {
    use std::os::unix::fs::PermissionsExt;

    use nfs3_server::nfs3_types::nfs3::ftype3;

    let (dir, mirror, root) = create_test_fs_with_files(&["target"]).await;
    let target_path = dir.path().join("target");
    fs::set_permissions(&target_path, std::fs::Permissions::from_mode(0o644))
        .await
        .unwrap();
    let before = fs::metadata(&target_path).await.unwrap();
    let link = filename3::from(b"link".as_slice());
    let target = nfspath3::from(b"target".as_slice());
    let mode = sattr3 {
        mode: set_mode3::Some(0o600),
        ..sattr3::default()
    };
    let (id, meta) = mirror.symlink(&root, &link, &target, &mode).await.unwrap();
    assert_eq!(meta.type_, ftype3::NF3LNK);
    assert_eq!(
        fs::metadata(&target_path)
            .await
            .unwrap()
            .permissions()
            .mode(),
        before.permissions().mode()
    );

    let size = sattr3 {
        size: set_size3::Some(0),
        ..sattr3::default()
    };
    assert_eq!(
        mirror.setattr(&id, size).await.err(),
        Some(nfsstat3::NFS3ERR_INVAL)
    );
    let mtime = sattr3 {
        mtime: set_mtime::SET_TO_CLIENT_TIME(nfs3_server::nfs3_types::nfs3::nfstime3 {
            seconds: 1,
            nseconds: 0,
        }),
        ..sattr3::default()
    };
    for attr in [mode, mtime] {
        assert_eq!(
            mirror.setattr(&id, attr).await.err(),
            Some(nfsstat3::NFS3ERR_NOTSUPP)
        );
    }
    let meta = mirror.setattr(&id, sattr3::default()).await.unwrap();
    assert_eq!(meta.type_, ftype3::NF3LNK);
    let after = fs::metadata(&target_path).await.unwrap();
    assert_eq!(after.permissions().mode(), before.permissions().mode());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    assert_eq!(fs::read(target_path).await.unwrap(), b"content");
}

async fn park_readdir_page(fs: &Fs, dir: FileHandleU64) -> u64 {
    let mut entries = fs.readdir(&dir, 0).await.unwrap();
    let NextResult::Ok(entry) = entries.next().await else {
        panic!("expected first READDIR entry");
    };
    entry.cookie
}

#[tokio::test]
async fn a_parked_directory_cursor_does_not_block_mutation() {
    let (_dir, mirror, root) = create_test_fs_with_files(&["first", "second"]).await;
    let cookie = park_readdir_page(&mirror, root).await;
    let directory = filename3::from(b"new".as_slice());
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        mirror.mkdir(&root, &directory, sattr3::default()),
    )
    .await
    .expect("parked cursor blocked a mutation")
    .expect("create directory between pages");
    let mut resumed = mirror.readdir(&root, cookie).await.expect("resume cursor");
    assert!(matches!(resumed.next().await, NextResult::Ok(_)));
}

#[tokio::test]
async fn live_iterator_does_not_block_getattr_behind_a_queued_mutation() {
    let (_dir, mirror, root) = create_test_fs_with_files(&["first", "second"]).await;
    let mut entries = mirror.readdir(&root, 0).await.unwrap();
    assert!(matches!(entries.next().await, NextResult::Ok(_)));
    let dir = filename3::from(b"new".as_slice());
    let blocker = mirror.namespace_lock.read().await;
    let mut mutation = std::pin::pin!(mirror.mkdir(&root, &dir, sattr3::default()));
    assert_pending(mutation.as_mut());
    drop(blocker);

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::try_join!(mutation, mirror.getattr(&root)).unwrap();
    })
    .await
    .expect("live iterator blocked the queued mutation and getattr");
    assert!(matches!(entries.next().await, NextResult::Ok(_)));
}

#[cfg(unix)]
#[tokio::test]
async fn relative_lookup_accepts_a_late_export_symlink_until_its_directory_disappears() {
    let temp = tempdir().unwrap();
    let export = temp.path().join("export");
    let link = temp.path().join("link");
    let mirror = Fs::new(&link);
    let root = mirror.root_dir();
    fs::create_dir(&export).await.unwrap();
    fs::symlink("export", &link).await.unwrap();

    let dot = filename3::from(b".".as_slice());
    assert_eq!(mirror.lookup(&root, &dot).await, Ok(root));
    let mut entries = mirror.readdir(&root, 0).await.unwrap();
    assert!(matches!(entries.next().await, NextResult::Eof));
    drop(entries);
    fs::remove_dir(export).await.unwrap();
    assert_eq!(
        mirror.lookup(&root, &dot).await,
        Err(nfsstat3::NFS3ERR_BADHANDLE)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_export_root_resolves_once_while_inner_symlinks_stay_rejected() {
    use nfs3_server::nfs3_types::nfs3::ftype3;

    let temp = tempdir().expect("create temporary directory");
    let export = temp.path().join("export");
    fs::create_dir_all(export.join("real"))
        .await
        .expect("create export directories");
    fs::write(export.join("child"), b"content")
        .await
        .expect("create export child");
    fs::write(export.join("real/nested"), b"content")
        .await
        .expect("create nested child");
    fs::symlink("real", export.join("inner_link"))
        .await
        .expect("create inner symlink");
    let export_link = temp.path().join("export_link");
    fs::symlink("export", &export_link)
        .await
        .expect("create export symlink");
    let mut with_slash = export_link.clone().into_os_string();
    with_slash.push("/");
    let mirrors = [Fs::new(&export_link), Fs::new(PathBuf::from(with_slash))];
    fs::remove_file(&export_link)
        .await
        .expect("remove configured symlink after initialization");

    let child = filename3::from(b"child".as_slice());
    let dot = filename3::from(b".".as_slice());
    let dotdot = filename3::from(b"..".as_slice());
    let nested = filename3::from(b"nested".as_slice());
    let inner_link = filename3::from(b"inner_link".as_slice());
    for mirror in mirrors {
        let root = mirror.root_dir();
        let id = mirror.lookup(&root, &child).await.expect("cold lookup");
        assert_eq!(mirror.lookup(&root, &dot).await, Ok(root));
        assert_eq!(mirror.lookup(&root, &dotdot).await, Ok(root));
        assert_eq!(
            mirror.getattr(&root).await.expect("export metadata").type_,
            ftype3::NF3DIR
        );
        let mut entries = mirror
            .readdir(&root, 0)
            .await
            .expect("open export directory");
        loop {
            match entries.next().await {
                NextResult::Ok(entry) if entry.name == child => {
                    assert_eq!(entry.fileid, id.as_u64());
                    break;
                }
                NextResult::Ok(_) => {}
                NextResult::Eof => panic!("expected child in export directory"),
                NextResult::Err(error) => panic!("failed to list export directory: {error:?}"),
            }
        }

        let inner_id = mirror
            .lookup(&root, &inner_link)
            .await
            .expect("find inner symlink");
        for name in [&dot, &nested] {
            assert_eq!(
                mirror.lookup(&inner_id, name).await,
                Err(nfsstat3::NFS3ERR_NOTDIR)
            );
        }
    }
}

#[tokio::test]
async fn rejects_path_escape_names_at_every_entry_point() {
    let (_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let valid = filename3::from(b"file".as_slice());
    let target = nfspath3::from(b"target".as_slice());
    for bytes in [b"/tmp/x".as_slice(), b"a/b"] {
        let invalid = filename3::from(bytes);
        assert_eq!(
            fs.lookup(&root, &invalid).await,
            Err(nfsstat3::NFS3ERR_NOENT)
        );
        assert!(matches!(
            fs.create(&root, &invalid, sattr3::default()).await,
            Err(nfsstat3::NFS3ERR_INVAL)
        ));
        assert_eq!(
            fs.create_exclusive(&root, &invalid, createverf3([0; 8]))
                .await,
            Err(nfsstat3::NFS3ERR_INVAL)
        );
        assert!(matches!(
            fs.mkdir(&root, &invalid, sattr3::default()).await,
            Err(nfsstat3::NFS3ERR_INVAL)
        ));
        assert!(matches!(
            fs.symlink(&root, &invalid, &target, &sattr3::default())
                .await,
            Err(nfsstat3::NFS3ERR_INVAL)
        ));
        assert_eq!(
            fs.remove(&root, &invalid).await,
            Err(nfsstat3::NFS3ERR_INVAL)
        );
        assert_eq!(
            fs.rename(&root, &valid, &root, &invalid).await,
            Err(nfsstat3::NFS3ERR_INVAL)
        );
        assert_eq!(
            fs.rename(&root, &invalid, &root, &valid).await,
            Err(nfsstat3::NFS3ERR_INVAL)
        );
    }
    assert!(fs.cache.is_empty());
}

#[tokio::test]
async fn rename_of_uncached_paths_does_not_allocate_handles() {
    let (_dir, fs, root) = create_test_fs_with_files(&["from"]).await;
    let from = filename3::from(b"from".as_slice());
    let to = filename3::from(b"to".as_slice());
    assert_eq!(fs.rename(&root, &from, &root, &to).await, Ok(()));
    assert!(fs.cache.is_empty());
    assert_eq!(fs.lookup(&root, &from).await, Err(nfsstat3::NFS3ERR_NOENT));
    let id = fs.lookup(&root, &to).await.expect("look up destination");
    assert_eq!(
        fs.resolve(id).map(ResolvedPath::into_path),
        Ok(fs.resolve(root).expect("root path").path().join("to"))
    );
}

#[cfg(unix)]
#[test]
fn fifo_operations_leave_the_mirror_available() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (dir, fs, root) = create_test_fs_with_files(&["file"]).await;
            let fifo_path = dir.path().join("fifo");
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(&fifo_path)
                    .status()
                    .unwrap()
                    .success()
            );
            std::os::unix::fs::symlink("fifo", dir.path().join("link")).unwrap();

            let fifo = b"fifo".as_slice().into();
            let fifo_id = fs.lookup(&root, &fifo).await.unwrap();
            let link_id = fs.lookup(&root, &b"link".as_slice().into()).await.unwrap();
            for id in [fifo_id, link_id] {
                assert_eq!(fs.read(&id, 0, 1).await, Err(nfsstat3::NFS3ERR_INVAL));
            }
            for size in [set_size3::None, set_size3::Some(0)] {
                let attr = sattr3 {
                    size,
                    ..sattr3::default()
                };
                assert_eq!(
                    fs.create(&root, &fifo, attr).await.unwrap_err(),
                    nfsstat3::NFS3ERR_EXIST
                );
            }
            fs.remove(&root, &fifo).await.unwrap();
            let file_id = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
            assert_eq!(
                fs.read(&file_id, 0, 32).await.unwrap(),
                (Bytes::from_static(b"content"), true)
            );
        })
        .await
    });
    // A regressed blocking open must not make runtime teardown wait indefinitely.
    runtime.shutdown_background();
    result.expect("FIFO operations timed out");
}

#[cfg(unix)]
#[tokio::test]
async fn read_through_symlink_to_directory_returns_isdir() {
    let (dir, fs, root) = create_test_fs_with_files(&[]).await;
    std::os::unix::fs::symlink(".", dir.path().join("link")).unwrap();
    let id = fs.lookup(&root, &b"link".as_slice().into()).await.unwrap();
    assert_eq!(fs.read(&id, 0, 1).await, Err(nfsstat3::NFS3ERR_ISDIR));
}

#[cfg(unix)]
#[tokio::test]
async fn unchecked_create_does_not_truncate_a_symlink_target() {
    let (dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    std::os::unix::fs::symlink("file", dir.path().join("link")).unwrap();
    let attr = sattr3 {
        size: set_size3::Some(0),
        ..sattr3::default()
    };
    assert_eq!(
        fs.create(&root, &b"link".as_slice().into(), attr)
            .await
            .unwrap_err(),
        nfsstat3::NFS3ERR_EXIST
    );
    assert_eq!(std::fs::read(dir.path().join("file")).unwrap(), b"content");
}

#[test]
fn racing_cold_writes_keep_the_first_descriptor() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        // Queue both misses before the first worker can open and publish its descriptor.
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let (_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
            let id = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
            let (release, wait) = std::sync::mpsc::channel();
            let block = tokio::task::spawn_blocking(move || wait.recv().unwrap());
            let mut first =
                std::pin::pin!(
                    fs.write(&id, 0, Bytes::from_static(b"left"), stable_how::UNSTABLE,)
                );
            let mut second = std::pin::pin!(fs.write(
                &id,
                4,
                Bytes::from_static(b"right"),
                stable_how::UNSTABLE,
            ));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(first.as_mut().poll(&mut cx).is_pending());
            assert!(second.as_mut().poll(&mut cx).is_pending());
            release.send(()).unwrap();
            block.await.unwrap();
            let (_, committed) = first.await.unwrap();
            assert_eq!(committed, stable_how::UNSTABLE);
            let Lookup::Hit(winner) = fs.file_cache.lookup_writable(id).await else {
                panic!("first writer should be cached");
            };
            let (_, committed) = second.await.unwrap();
            assert_eq!(committed, stable_how::FILE_SYNC);
            let Lookup::Hit(cached) = fs.file_cache.lookup_writable(id).await else {
                panic!("first writer should still be cached");
            };
            assert!(cached.file().ptr_eq(winner.file()));
            fs.commit(&id, 0, 0).await.unwrap();
        });
}

#[cfg(unix)]
#[tokio::test]
async fn stale_write_reopens_and_commit_ignores_external_path_changes_on_hit() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let path = dir.path().join("file");
    let id = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    let data = Bytes::from_static(b"updated");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    fs.write(&id, 0, data.clone(), stable_how::UNSTABLE)
        .await
        .unwrap();
    let Lookup::Hit(original) = fs.file_cache.lookup_writable(id).await else {
        panic!("expected the first descriptor to be cached");
    };
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (_, committed) = fs.write(&id, 0, data, stable_how::UNSTABLE).await.unwrap();
    assert_eq!(committed, stable_how::UNSTABLE);
    let Lookup::Hit(reopened) = fs.file_cache.lookup_writable(id).await else {
        panic!("expected the reopened descriptor to be cached");
    };
    assert!(!original.file().ptr_eq(reopened.file()));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    fs.commit(&id, 0, 0).await.unwrap();
    std::fs::rename(path, dir.path().join("renamed")).unwrap();
    fs.commit(&id, 0, 0).await.unwrap();
    assert_eq!(fs.read(&id, 0, 1).await, Err(nfsstat3::NFS3ERR_NOENT));
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_NOENT));
}

#[tokio::test]
async fn commit_on_cache_miss_requires_a_regular_existing_file() {
    let (dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let id = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    fs.commit(&id, 1, 2).await.unwrap();
    assert_eq!(fs.commit(&root, 0, 0).await, Err(nfsstat3::NFS3ERR_INVAL));
    tokio::fs::remove_file(dir.path().join("file"))
        .await
        .unwrap();
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_NOENT));
}

#[cfg(unix)]
#[tokio::test]
async fn commit_on_cache_miss_does_not_follow_symlinks() {
    let (dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    std::os::unix::fs::symlink("file", dir.path().join("link")).unwrap();
    let id = fs.lookup(&root, &b"link".as_slice().into()).await.unwrap();
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_INVAL));
}

#[tokio::test]
async fn sync_failure_survives_eviction_and_reopen_until_path_mutation() {
    let (_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let name = b"file".as_slice().into();
    let id = fs.lookup(&root, &name).await.unwrap();
    let data = Bytes::from_static(b"updated");
    fs.write(&id, 0, data.clone(), stable_how::UNSTABLE)
        .await
        .unwrap();
    let Lookup::Hit(cached) = fs.file_cache.lookup_writable(id).await else {
        panic!("expected a cached descriptor");
    };
    cached.file().fail_next_sync();
    drop(cached);
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_NOSPC));
    assert!(matches!(
        fs.file_cache.lookup_writable(id).await,
        Lookup::Miss(_)
    ));
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));
    for _ in 0..2 {
        let (_, committed) = fs
            .write(&id, 0, data.clone(), stable_how::UNSTABLE)
            .await
            .unwrap();
        assert_eq!(committed, stable_how::FILE_SYNC);
    }
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));

    fs.remove(&root, &name).await.unwrap();
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_NOENT));
    let (recreated, _) = fs.create(&root, &name, sattr3::default()).await.unwrap();
    assert_eq!(recreated, id);
    let (_, committed) = fs.write(&id, 0, data, stable_how::UNSTABLE).await.unwrap();
    assert_eq!(committed, stable_how::UNSTABLE);
    fs.commit(&id, 0, 0).await.unwrap();
}

#[tokio::test]
async fn rename_waits_for_sync_failure_even_if_the_request_is_cancelled() {
    for (cancel, repeated) in [(false, false), (true, false), (false, true)] {
        let (_dir, fs, root) = create_test_fs_with_files(&["a"]).await;
        let a = b"a".as_slice().into();
        let b = b"b".as_slice().into();
        let id = if repeated {
            fail_file_sync(&fs, &root, &a).await
        } else {
            fs.lookup(&root, &a).await.unwrap()
        };
        let data = Bytes::from_static(b"updated");
        fs.write(&id, 0, data.clone(), stable_how::UNSTABLE)
            .await
            .unwrap();
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let Lookup::Hit(cached) = fs.file_cache.lookup_writable(id).await else {
            panic!("expected a cached descriptor");
        };
        cached.file().pause_next_sync(entered, wait);
        cached.file().fail_next_sync();
        drop(cached);

        let mut sync = Box::pin(async {
            if repeated {
                fs.write(&id, 0, data, stable_how::FILE_SYNC)
                    .await
                    .map(|_| ())
            } else {
                fs.commit(&id, 0, 0).await
            }
        });
        assert_pending(sync.as_mut());
        started.await.unwrap();
        let mut rename = std::pin::pin!(fs.rename(&root, &a, &root, &b));
        assert_pending(rename.as_mut());
        if cancel {
            drop(sync);
            release.send(()).unwrap();
        } else {
            release.send(()).unwrap();
            assert_eq!(sync.await, Err(nfsstat3::NFS3ERR_NOSPC));
        }
        rename.await.unwrap();

        let b_id = fs.lookup(&root, &b).await.unwrap();
        assert_eq!(fs.commit(&b_id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));
        let new_a = fs
            .create_exclusive(&root, &a, createverf3::default())
            .await
            .unwrap();
        assert_eq!(new_a, id);
        fs.commit(&new_a, 0, 0).await.unwrap();
    }
}

#[tokio::test]
async fn chained_renames_move_failures_in_order_even_if_the_first_is_cancelled() {
    for cancel in [false, true] {
        let (_dir, fs, root) = create_test_fs_with_files(&["a"]).await;
        let root_path = fs.resolve(root).expect("root path").into_path();
        let a = b"a".as_slice().into();
        let b = b"b".as_slice().into();
        let c = b"c".as_slice().into();
        fail_file_sync(&fs, &root, &a).await;

        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        let mut first = Box::pin(fs.file_cache.with_renamed_paths(
            root_path.join("a"),
            root_path.join("b"),
            |from, to, _| async move {
                tokio::fs::rename(from, to).await?;
                entered.send(()).unwrap();
                wait.await.unwrap();
                Ok::<_, std::io::Error>(file_cache::RenameOutcome::Renamed)
            },
        ));
        assert_pending(first.as_mut());
        started.await.unwrap();
        let mut second = std::pin::pin!(fs.rename(&root, &b, &root, &c));
        assert_pending(second.as_mut());
        if cancel {
            drop(first);
            release.send(()).unwrap();
            second.await.unwrap();
        } else {
            release.send(()).unwrap();
            second.await.unwrap();
            first.await.unwrap();
        }
        let id = fs.lookup(&root, &c).await.unwrap();
        assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));
    }
}

fn assert_pending<T>(future: std::pin::Pin<&mut impl Future<Output = T>>) {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(future.poll(&mut cx).is_pending());
}

#[tokio::test]
async fn rename_round_trip_preserves_sync_failure() {
    let (_dir, fs, root) = create_test_fs_with_files(&["a"]).await;
    let a = b"a".as_slice().into();
    let b = b"b".as_slice().into();
    let id = fail_file_sync(&fs, &root, &a).await;

    fs.rename(&root, &a, &root, &b).await.unwrap();
    fs.rename(&root, &b, &root, &a).await.unwrap();
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));
    let (_, committed) = fs
        .write(&id, 0, Bytes::from_static(b"updated"), stable_how::UNSTABLE)
        .await
        .unwrap();
    assert_eq!(committed, stable_how::FILE_SYNC);
}

#[tokio::test]
async fn rename_then_recreate_clears_old_path_and_keeps_failure_on_renamed_file() {
    let (_dir, fs, root) = create_test_fs_with_files(&["a"]).await;
    let a = b"a".as_slice().into();
    let b = b"b".as_slice().into();
    let old_a = fail_file_sync(&fs, &root, &a).await;
    let data = Bytes::from_static(b"updated");

    fs.rename(&root, &a, &root, &b).await.unwrap();
    let b_id = fs.lookup(&root, &b).await.unwrap();
    assert_eq!(fs.commit(&b_id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));
    let (_, committed) = fs
        .write(&b_id, 0, data.clone(), stable_how::UNSTABLE)
        .await
        .unwrap();
    assert_eq!(committed, stable_how::FILE_SYNC);

    let new_a = fs
        .create_exclusive(&root, &a, createverf3::default())
        .await
        .unwrap();
    assert_eq!(old_a, new_a);
    fs.commit(&new_a, 0, 0).await.unwrap();
    let (_, committed) = fs
        .write(&new_a, 0, data, stable_how::UNSTABLE)
        .await
        .unwrap();
    assert_eq!(committed, stable_how::UNSTABLE);
    fs.commit(&new_a, 0, 0).await.unwrap();
    assert_eq!(fs.commit(&b_id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));
}

#[cfg(unix)]
#[tokio::test]
async fn same_inode_rename_is_noop_and_preserves_sync_failures() {
    for failed_name in [b"b", b"a"] {
        let (dir, fs, root) = create_test_fs_with_files(&["a"]).await;
        let a_path = dir.path().join("a");
        let b_path = dir.path().join("b");
        std::fs::hard_link(&a_path, &b_path).unwrap();
        let id = fail_file_sync(&fs, &root, &failed_name.as_slice().into()).await;

        fs.rename(
            &root,
            &b"a".as_slice().into(),
            &root,
            &b"b".as_slice().into(),
        )
        .await
        .unwrap();
        assert!(a_path.is_file() && b_path.is_file());
        assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));
        let (_, committed) = fs
            .write(&id, 0, Bytes::from_static(b"updated"), stable_how::UNSTABLE)
            .await
            .unwrap();
        assert_eq!(committed, stable_how::FILE_SYNC);
    }
}

#[tokio::test]
async fn rename_overwrite_clears_destination_sync_failure() {
    let (_dir, fs, root) = create_test_fs_with_files(&["b", "clean"]).await;
    let b = b"b".as_slice().into();
    let clean = b"clean".as_slice().into();
    let id = fail_file_sync(&fs, &root, &b).await;

    fs.rename(&root, &clean, &root, &b).await.unwrap();
    let (_, committed) = fs
        .write(&id, 0, Bytes::from_static(b"updated"), stable_how::UNSTABLE)
        .await
        .unwrap();
    assert_eq!(committed, stable_how::UNSTABLE);
    fs.commit(&id, 0, 0).await.unwrap();
}

async fn fail_file_sync(fs: &Fs, root: &FileHandleU64, name: &filename3<'_>) -> FileHandleU64 {
    let id = fs.lookup(root, name).await.unwrap();
    fs.write(&id, 0, Bytes::from_static(b"updated"), stable_how::UNSTABLE)
        .await
        .unwrap();
    let Lookup::Hit(cached) = fs.file_cache.lookup_writable(id).await else {
        panic!("expected a cached descriptor");
    };
    cached.file().fail_next_sync();
    drop(cached);
    assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_NOSPC));
    id
}

#[tokio::test]
async fn unchecked_create_clears_sync_failure_only_when_truncating_to_zero() {
    let (_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let name = b"file".as_slice().into();
    let id = fail_file_sync(&fs, &root, &name).await;
    let data = Bytes::from_static(b"updated");

    for size in [set_size3::None, set_size3::Some(2)] {
        fs.create(
            &root,
            &name,
            sattr3 {
                size,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(fs.commit(&id, 0, 0).await, Err(nfsstat3::NFS3ERR_IO));
    }

    let (_, attr) = fs
        .create(
            &root,
            &name,
            sattr3 {
                size: set_size3::Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(attr.size, 0);
    let (_, committed) = fs.write(&id, 0, data, stable_how::UNSTABLE).await.unwrap();
    assert_eq!(committed, stable_how::UNSTABLE);
    fs.commit(&id, 0, 0).await.unwrap();
}

#[tokio::test]
async fn unchecked_create_without_size_preserves_existing_content() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["file.txt"]).await;
    let (_, attr) = fs
        .create(&root, &b"file.txt".as_slice().into(), sattr3::default())
        .await
        .expect("create existing file");

    assert_eq!(attr.size, 7);
    assert_eq!(
        fs::read(temp_dir.path().join("file.txt")).await.unwrap(),
        b"content"
    );
}

#[tokio::test]
async fn unchecked_create_with_smaller_size_preserves_existing_prefix() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["file.txt"]).await;
    let (_, attr) = fs
        .create(
            &root,
            &b"file.txt".as_slice().into(),
            sattr3 {
                size: set_size3::Some(3),
                ..Default::default()
            },
        )
        .await
        .expect("resize existing file");

    assert_eq!(attr.size, 3);
    assert_eq!(
        fs::read(temp_dir.path().join("file.txt")).await.unwrap(),
        b"con"
    );
}

#[tokio::test]
async fn read_reports_eof_for_offsets_at_or_beyond_file_end() {
    let (_temp_dir, fs, root) = create_test_fs_with_files(&["file.txt"]).await;
    let file = fs
        .lookup(&root, &b"file.txt".as_slice().into())
        .await
        .expect("look up test file");

    for (offset, count, expected_eof) in [(6, 0, false), (7, 0, true), (8, 1, true)] {
        let (data, eof) = NfsReadFileSystem::read(&fs, &file, offset, count)
            .await
            .expect("read test file");
        assert_eq!(data.as_ref(), b"");
        assert_eq!(eof, expected_eof, "offset={offset}, count={count}");
    }
}

#[tokio::test]
async fn read_after_remove_and_recreate() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let name = b"file".as_slice().into();
    let handle = fs.lookup(&root, &name).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

    fs.remove(&root, &name).await.unwrap();
    assert_eq!(fs.lookup(&root, &name).await, Ok(handle));
    assert_eq!(
        fs.getattr(&handle).await.expect_err("file was removed"),
        nfsstat3::NFS3ERR_NOENT
    );
    assert_eq!(fs.read(&handle, 0, 64).await, Err(nfsstat3::NFS3ERR_NOENT));
    fs::write(temp_dir.path().join("file"), b"new")
        .await
        .unwrap();
    assert_eq!(fs.lookup(&root, &name).await, Ok(handle));
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"new"[..]);
}

#[tokio::test]
async fn read_observes_local_atomic_replacement() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

    let replacement = temp_dir.path().join("replacement");
    fs::write(&replacement, b"new").await.unwrap();
    fs::rename(replacement, temp_dir.path().join("file"))
        .await
        .unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"new"[..]);
}

#[tokio::test]
async fn read_observes_local_unlink_and_evicts_cached_handle() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);
    assert!(matches!(fs.file_cache.lookup(handle).await, Lookup::Hit(_)));

    fs::remove_file(temp_dir.path().join("file")).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await, Err(nfsstat3::NFS3ERR_NOENT));
    assert!(matches!(
        fs.file_cache.lookup(handle).await,
        Lookup::Miss(_)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn read_observes_local_permission_revocation() {
    use std::os::unix::fs::PermissionsExt;

    let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let path = temp_dir.path().join("file");
    let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);
    let Lookup::Hit(original) = fs.file_cache.lookup(handle).await else {
        panic!("expected a cached descriptor");
    };

    let permissions = std::fs::metadata(&path).unwrap().permissions();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let fresh = std::fs::File::open(&path);
    let result = fs.read(&handle, 0, 64).await;
    std::fs::set_permissions(&path, permissions).unwrap();

    if let Err(error) = fresh {
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(result, Err(nfsstat3::NFS3ERR_ACCES));
        assert!(matches!(
            fs.file_cache.lookup(handle).await,
            Lookup::Miss(_)
        ));
    } else {
        assert_eq!(result.unwrap().0, b"content"[..]);
        let Lookup::Hit(reopened) = fs.file_cache.lookup(handle).await else {
            panic!("expected a reopened descriptor");
        };
        assert!(!original.file().ptr_eq(reopened.file()));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn reading_symlink_observes_target_replacement_immediately() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["target"]).await;
    let target = temp_dir.path().join("target");
    let replacement = temp_dir.path().join("replacement");
    fs::write(&replacement, b"new").await.unwrap();
    fs::symlink("target", temp_dir.path().join("link"))
        .await
        .unwrap();
    let handle = fs.lookup(&root, &b"link".as_slice().into()).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

    fs::rename(replacement, target).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"new"[..]);
}

#[tokio::test]
async fn nfs_create_evicts_a_locally_deleted_file() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let name = b"file".as_slice().into();
    let handle = fs.lookup(&root, &name).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

    fs::remove_file(temp_dir.path().join("file")).await.unwrap();
    let (created, _) = fs.create(&root, &name, sattr3::default()).await.unwrap();
    assert_eq!(created, handle);
    fs.write(
        &created,
        0,
        Bytes::from_static(b"new"),
        stable_how::FILE_SYNC,
    )
    .await
    .unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"new"[..]);
}

#[tokio::test]
async fn read_after_rename_over_cached_target() {
    assert_read_after_rename(false).await;
}

#[tokio::test]
async fn read_after_rename_to_locally_removed_target() {
    assert_read_after_rename(true).await;
}

async fn assert_read_after_rename(remove_target_locally: bool) {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["source", "target"]).await;
    let target_path = temp_dir.path().join("target");
    fs::write(&target_path, b"old").await.unwrap();
    let from = b"source".as_slice().into();
    let to = b"target".as_slice().into();
    let source = fs.lookup(&root, &from).await.unwrap();
    let target = fs.lookup(&root, &to).await.unwrap();
    assert_eq!(fs.read(&source, 0, 64).await.unwrap().0, b"content"[..]);
    assert_eq!(fs.read(&target, 0, 64).await.unwrap().0, b"old"[..]);

    if remove_target_locally {
        fs::remove_file(target_path).await.unwrap();
    }
    fs.rename(&root, &from, &root, &to).await.unwrap();
    assert_eq!(fs.read(&source, 0, 64).await, Err(nfsstat3::NFS3ERR_NOENT));
    assert_eq!(fs.read(&target, 0, 64).await.unwrap().0, b"content"[..]);
}

#[tokio::test]
async fn read_after_rename_parent_directory() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&[]).await;
    let parent = temp_dir.path().join("parent");
    fs::create_dir(&parent).await.unwrap();
    fs::write(parent.join("file"), b"nested").await.unwrap();
    let from = b"parent".as_slice().into();
    let to = b"renamed".as_slice().into();
    let name = b"file".as_slice().into();
    let dir = fs.lookup(&root, &from).await.unwrap();
    let old = fs.lookup(&dir, &name).await.unwrap();
    assert_eq!(fs.read(&old, 0, 64).await.unwrap().0, b"nested"[..]);

    fs.rename(&root, &from, &root, &to).await.unwrap();
    assert_eq!(fs.read(&old, 0, 64).await, Err(nfsstat3::NFS3ERR_NOENT));
    let dir = fs.lookup(&root, &to).await.unwrap();
    let new = fs.lookup(&dir, &name).await.unwrap();
    assert_eq!(fs.read(&new, 0, 64).await.unwrap().0, b"nested"[..]);
}

#[tokio::test]
async fn cached_read_sees_writes_and_truncation() {
    let (_temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let name = b"file".as_slice().into();
    let handle = fs.lookup(&root, &name).await.unwrap();
    assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);
    let Lookup::Hit(read_only) = fs.file_cache.lookup(handle).await else {
        panic!("expected a read-only descriptor");
    };
    assert!(!read_only.file().is_writable());

    let data = Bytes::from_static(b"updated!");
    fs.write(&handle, 0, data.clone(), stable_how::FILE_SYNC)
        .await
        .unwrap();
    let Lookup::Hit(upgraded) = fs.file_cache.lookup_writable(handle).await else {
        panic!("expected an upgraded writable descriptor");
    };
    assert!(!read_only.file().ptr_eq(upgraded.file()));
    assert_eq!(fs.read(&handle, 0, 64).await, Ok((data, true)));
    fs.write(&handle, 7, Bytes::from_static(b"?"), stable_how::FILE_SYNC)
        .await
        .unwrap();
    let Lookup::Hit(current) = fs.file_cache.lookup(handle).await else {
        panic!("expected the upgraded descriptor to remain cached");
    };
    assert!(current.file().ptr_eq(upgraded.file()));
    fs.setattr(
        &handle,
        sattr3 {
            size: set_size3::Some(2),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        fs.read(&handle, 0, 64).await,
        Ok((Bytes::from_static(b"up"), true))
    );
}

#[tokio::test]
async fn write_reports_the_stability_actually_used() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["file.txt"]).await;
    let file = fs
        .lookup(&root, &b"file.txt".as_slice().into())
        .await
        .expect("look up test file");

    let mut cached = None;
    for (stable, expected, data) in [
        (stable_how::UNSTABLE, stable_how::UNSTABLE, b"first!!"),
        (stable_how::DATA_SYNC, stable_how::FILE_SYNC, b"second!"),
        (stable_how::FILE_SYNC, stable_how::FILE_SYNC, b"third!!"),
    ] {
        let (_, committed) = fs
            .write(&file, 1, Bytes::from_static(data), stable)
            .await
            .expect("write test file");
        assert_eq!(committed, expected, "requested {stable:?}");
        let Lookup::Hit(written) = fs.file_cache.lookup_writable(file).await else {
            panic!("expected a cached writable descriptor");
        };
        let original: &OpenFile = cached.get_or_insert_with(|| written.file().clone());
        assert!(written.file().ptr_eq(original));
        let (read, eof) = fs.read(&file, 1, 64).await.unwrap();
        assert_eq!(read.as_ref(), data);
        assert!(eof);
        let Lookup::Hit(after_read) = fs.file_cache.lookup(file).await else {
            panic!("expected the writable descriptor to remain cached after a read");
        };
        assert!(after_read.file().ptr_eq(original));
        let content = fs::read(temp_dir.path().join("file.txt"))
            .await
            .expect("read test file");
        assert_eq!(&content[..1], b"c");
        assert_eq!(&content[1..], data);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn denied_write_upgrade_preserves_read_only_entry() {
    use std::os::unix::fs::PermissionsExt;

    let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let path = temp_dir.path().join("file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    if std::fs::OpenOptions::new().write(true).open(&path).is_ok() {
        return; // A privileged test process can bypass mode bits.
    }
    let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    fs.read(&handle, 0, 64).await.unwrap();
    let Lookup::Hit(original) = fs.file_cache.lookup(handle).await else {
        panic!("expected a cached read-only descriptor");
    };
    let result = fs
        .write(
            &handle,
            0,
            Bytes::from_static(b"new"),
            stable_how::FILE_SYNC,
        )
        .await;
    assert_eq!(result.unwrap_err(), nfsstat3::NFS3ERR_ACCES);
    let Lookup::Hit(current) = fs.file_cache.lookup(handle).await else {
        panic!("expected the read-only descriptor to remain cached");
    };
    assert!(original.file().ptr_eq(current.file()));
}

#[cfg(unix)]
#[tokio::test]
async fn write_evicts_descriptor_after_local_permission_revocation() {
    use std::os::unix::fs::PermissionsExt;

    let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let path = temp_dir.path().join("file");
    let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    let data = Bytes::from_static(b"new");
    fs.write(&handle, 0, data.clone(), stable_how::FILE_SYNC)
        .await
        .unwrap();
    let Lookup::Hit(original) = fs.file_cache.lookup_writable(handle).await else {
        panic!("expected a cached writable descriptor");
    };
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(
        original
            .file()
            .write_if_same_blocking(0, &data, WriteSync::Durable)
            .unwrap(),
        open_file::WriteOutcome::Stale
    ));
    let fresh = std::fs::OpenOptions::new().write(true).open(&path);
    let result = fs.write(&handle, 0, data, stable_how::FILE_SYNC).await;
    if let Err(error) = fresh {
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        assert_eq!(result.unwrap_err(), nfsstat3::NFS3ERR_ACCES);
        assert!(matches!(
            fs.file_cache.lookup(handle).await,
            Lookup::Miss(_)
        ));
    } else {
        result.unwrap();
        let Lookup::Hit(reopened) = fs.file_cache.lookup_writable(handle).await else {
            panic!("expected a reopened writable descriptor");
        };
        assert!(!original.file().ptr_eq(reopened.file()));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn write_only_file_is_written_without_caching() {
    use std::os::unix::fs::PermissionsExt;

    let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let path = temp_dir.path().join("file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();
    if std::fs::File::open(&path).is_ok() {
        return; // A privileged test process can bypass mode bits.
    }
    let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    let (_, committed) = fs
        .write(
            &handle,
            0,
            Bytes::from_static(b"replace"),
            stable_how::UNSTABLE,
        )
        .await
        .unwrap();
    assert_eq!(committed, stable_how::FILE_SYNC);
    assert!(matches!(
        fs.file_cache.lookup(handle).await,
        Lookup::Miss(_)
    ));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"replace");
}

#[tokio::test]
async fn write_rejects_directory() {
    let (_temp_dir, fs, root) = create_test_fs_with_files(&[]).await;
    let result = fs
        .write(&root, 0, Bytes::from_static(b"new"), stable_how::FILE_SYNC)
        .await;
    assert_eq!(result.unwrap_err(), nfsstat3::NFS3ERR_INVAL);
}

#[cfg(unix)]
#[tokio::test]
async fn write_rejects_symlink_without_modifying_target() {
    let (temp_dir, fs, root) = create_test_fs_with_files(&["target"]).await;
    fs::symlink("target", temp_dir.path().join("link"))
        .await
        .unwrap();
    let link = fs.lookup(&root, &b"link".as_slice().into()).await.unwrap();
    let result = fs
        .write(&link, 0, Bytes::from_static(b"new"), stable_how::FILE_SYNC)
        .await;
    assert_eq!(result.unwrap_err(), nfsstat3::NFS3ERR_INVAL);
    assert_eq!(
        std::fs::read(temp_dir.path().join("target")).unwrap(),
        b"content"
    );
}

#[tokio::test]
async fn paginated_listings_cross_batch_boundaries() {
    let (dir, fs, root) = create_test_fs_with_files(&[]).await;
    let names: Vec<_> = (0..150).map(|index| format!("file-{index}")).collect();
    for name in &names {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    let expected: HashSet<_> = names.iter().map(std::ffi::OsStr::new).collect();

    let mut cookie = 0;
    let mut remaining = expected.clone();
    'names: loop {
        let mut page = fs.readdir(&root, cookie).await.unwrap();
        for _ in 0..23 {
            match page.next().await {
                NextResult::Ok(entry) => {
                    cookie = entry.cookie;
                    assert!(remaining.remove(entry.name.as_os_str()));
                }
                NextResult::Eof => break 'names,
                NextResult::Err(error) => panic!("READDIR failed: {error}"),
            }
        }
    }
    assert!(remaining.is_empty());

    let mut cookie = 0;
    let mut remaining = expected;
    'plus: loop {
        let mut page = fs.readdirplus(&root, cookie).await.unwrap();
        for _ in 0..23 {
            match page.next().await {
                NextResult::Ok(entry) => {
                    cookie = entry.cookie;
                    let attributes = entry.name_attributes.expect("file attributes");
                    assert_eq!(attributes.fileid, entry.fileid);
                    assert_eq!(attributes.size, entry.name.as_os_str().len() as u64);
                    assert_eq!(entry.name_handle, Some(FileHandleU64::new(entry.fileid)));
                    assert!(remaining.remove(entry.name.as_os_str()));
                }
                NextResult::Eof => break 'plus,
                NextResult::Err(error) => panic!("READDIRPLUS failed: {error}"),
            }
        }
    }
    assert!(remaining.is_empty());
}

#[tokio::test]
async fn readdirplus_refreshes_remaining_metadata_across_chunks_after_pagination() {
    let (dir, fs, root) = create_test_fs_with_files(&[]).await;
    let mut remaining = HashSet::new();
    for index in 0..70 {
        let name = format!("file-{index}");
        std::fs::write(dir.path().join(&name), b"old").unwrap();
        remaining.insert(name);
    }

    let mut page = fs.readdirplus(&root, 0).await.unwrap();
    let mut cookie = 0;
    for _ in 0..9 {
        let NextResult::Ok(entry) = page.next().await else {
            panic!("expected a first-page entry");
        };
        assert_eq!(entry.name_attributes.unwrap().size, 3);
        assert!(remaining.remove(entry.name.as_os_str().to_str().unwrap()));
        cookie = entry.cookie;
    }
    drop(page);

    for name in &remaining {
        std::fs::write(dir.path().join(name), b"new content").unwrap();
    }

    let mut resumed = fs.readdirplus(&root, cookie).await.unwrap();
    loop {
        match resumed.next().await {
            NextResult::Ok(entry) => {
                assert_eq!(entry.name_attributes.unwrap().size, 11);
                assert!(remaining.remove(entry.name.as_os_str().to_str().unwrap()));
            }
            NextResult::Eof => break,
            NextResult::Err(error) => panic!("READDIRPLUS failed: {error}"),
        }
    }
    assert!(remaining.is_empty());
}

#[tokio::test]
async fn readdir_resume_switches_modes_and_refreshes_attributes() {
    let (dir, fs, root) = create_test_fs_with_files(&["one", "two", "three"]).await;
    let mut plus = fs.readdirplus(&root, 0).await.unwrap();
    let NextResult::Ok(first) = plus.next().await else {
        panic!("expected first entry");
    };
    let NextResult::Ok(second) = plus.next().await else {
        panic!("expected read-ahead entry");
    };
    assert_eq!(second.name_attributes.unwrap().size, 7);
    drop(plus);

    std::fs::write(dir.path().join(second.name.as_os_str()), b"updated size").unwrap();
    let mut plus = fs.readdirplus(&root, first.cookie).await.unwrap();
    let NextResult::Ok(refreshed) = plus.next().await else {
        panic!("expected replayed entry");
    };
    assert_eq!(refreshed.cookie, second.cookie);
    assert_eq!(refreshed.name_attributes.unwrap().size, 12);
    drop(plus);

    let mut names = fs.readdir(&root, refreshed.cookie).await.unwrap();
    let NextResult::Ok(third) = names.next().await else {
        panic!("expected buffered entry");
    };
    drop(names);

    let mut plus = fs.readdirplus(&root, second.cookie).await.unwrap();
    let NextResult::Ok(replayed) = plus.next().await else {
        panic!("expected cross-mode replayed entry");
    };
    assert_eq!(replayed.cookie, third.cookie);
    assert_eq!(replayed.name, third.name);
    assert_eq!(replayed.name_attributes.unwrap().size, 7);
    assert!(matches!(plus.next().await, NextResult::Eof));
}

#[tokio::test]
async fn readdirplus_resume_lists_vanished_buffered_entry_without_attributes() {
    let (dir, fs, root) = create_test_fs_with_files(&["one", "two"]).await;
    let mut names = fs.readdir(&root, 0).await.unwrap();
    let NextResult::Ok(first) = names.next().await else {
        panic!("expected first entry");
    };
    drop(names);
    let vanished = if first.name.as_os_str() == "one" {
        "two"
    } else {
        "one"
    };
    std::fs::remove_file(dir.path().join(vanished)).unwrap();

    let mut plus = fs.readdirplus(&root, first.cookie).await.unwrap();
    let NextResult::Ok(entry) = plus.next().await else {
        panic!("expected buffered entry");
    };
    assert_eq!(entry.name.as_os_str(), vanished);
    assert!(entry.name_attributes.is_none());
    assert!(matches!(plus.next().await, NextResult::Eof));
}

async fn assert_listing_open_error(fs: &Fs, dir: FileHandleU64, status: nfsstat3) {
    assert_eq!(fs.readdir(&dir, 0).await.err(), Some(status));
    assert_eq!(fs.readdirplus(&dir, 0).await.err(), Some(status));
}

#[tokio::test]
async fn listing_open_maps_file_and_missing_directory_errors() {
    let (dir, fs, root) = create_test_fs_with_files(&["file"]).await;
    let file = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
    assert_listing_open_error(&fs, file, nfsstat3::NFS3ERR_NOTDIR).await;

    std::fs::create_dir(dir.path().join("gone")).unwrap();
    let gone = fs.lookup(&root, &b"gone".as_slice().into()).await.unwrap();
    std::fs::remove_dir(dir.path().join("gone")).unwrap();
    assert_listing_open_error(&fs, gone, nfsstat3::NFS3ERR_NOENT).await;
}

#[cfg(unix)]
#[tokio::test]
async fn listing_open_rejects_directory_symlink() {
    let (dir, fs, root) = create_test_fs_with_files(&[]).await;
    std::fs::create_dir(dir.path().join("target")).unwrap();
    std::os::unix::fs::symlink("target", dir.path().join("link")).unwrap();
    let link = fs.lookup(&root, &b"link".as_slice().into()).await.unwrap();
    assert_listing_open_error(&fs, link, nfsstat3::NFS3ERR_NOTDIR).await;
}

#[cfg(unix)]
#[tokio::test]
async fn listing_open_maps_unreadable_directory_to_access_denied() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, fs, root) = create_test_fs_with_files(&[]).await;
    let path = dir.path().join("unreadable");
    std::fs::create_dir(&path).unwrap();
    let handle = fs
        .lookup(&root, &b"unreadable".as_slice().into())
        .await
        .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&path).is_ok() {
        return; // Root or equivalent privileges bypass mode bits.
    }
    assert_listing_open_error(&fs, handle, nfsstat3::NFS3ERR_ACCES).await;
}

#[tokio::test]
async fn readdir_resumes_before_read_ahead_entry() {
    let (_temp_dir, fs, root) = create_test_fs_with_files(&["first", "second"]).await;
    let mut iter = fs.readdir(&root, 0).await.unwrap();
    let NextResult::Ok(first) = iter.next().await else {
        panic!("expected first entry");
    };
    let NextResult::Ok(read_ahead) = iter.next().await else {
        panic!("expected read-ahead entry");
    };
    drop(iter);

    // Opening either continuation without polling must not invalidate the other.
    drop(fs.readdir(&root, read_ahead.cookie).await.unwrap());
    drop(fs.readdir(&root, first.cookie).await.unwrap());
    let mut rejected_again = fs.readdir(&root, first.cookie).await.unwrap();
    let NextResult::Ok(entry) = rejected_again.next().await else {
        panic!("expected replayed entry");
    };
    assert_eq!(entry, read_ahead);
    drop(rejected_again);

    let mut resumed = fs.readdir(&root, first.cookie).await.unwrap();
    let NextResult::Ok(entry) = resumed.next().await else {
        panic!("expected replayed entry");
    };
    assert_eq!(entry, read_ahead);
    assert!(matches!(resumed.next().await, NextResult::Eof));
    drop(resumed);
    assert!(matches!(
        fs.readdir(&root, entry.cookie).await,
        Err(nfsstat3::NFS3ERR_BAD_COOKIE)
    ));
}

#[tokio::test]
async fn readdirplus_resumes_before_read_ahead_entry() {
    let (_temp_dir, fs, root) = create_test_fs_with_files(&["first", "second", "third"]).await;
    let mut iter = fs.readdirplus(&root, 0).await.unwrap();
    let NextResult::Ok(first) = iter.next().await else {
        panic!("expected first entry");
    };
    let NextResult::Ok(read_ahead) = iter.next().await else {
        panic!("expected read-ahead entry");
    };
    drop(iter);

    // Dropping an unpolled continuation must also preserve the read-ahead entry.
    drop(fs.readdirplus(&root, first.cookie).await.unwrap());
    let mut resumed = fs.readdirplus(&root, first.cookie).await.unwrap();
    let NextResult::Ok(entry) = resumed.next().await else {
        panic!("expected replayed entry");
    };
    assert_eq!(entry.cookie, read_ahead.cookie);
    assert_eq!(entry.name, read_ahead.name);
    assert_eq!(entry.name_handle, read_ahead.name_handle);
    assert_eq!(
        entry.name_attributes.unwrap().fileid,
        read_ahead.name_attributes.unwrap().fileid
    );

    drop(resumed);
    drop(fs.readdirplus(&root, entry.cookie).await.unwrap());
    let mut tail = fs.readdirplus(&root, entry.cookie).await.unwrap();
    assert!(matches!(tail.next().await, NextResult::Ok(_)));
    assert!(matches!(tail.next().await, NextResult::Eof));
}

#[tokio::test]
async fn readdir_skips_pending_replay_when_resuming_at_latest_cookie() {
    let (_temp_dir, fs, root) = create_test_fs_with_files(&["first", "second"]).await;
    let mut iter = fs.readdir(&root, 0).await.unwrap();
    let NextResult::Ok(first) = iter.next().await else {
        panic!("expected first entry");
    };
    let NextResult::Ok(last) = iter.next().await else {
        panic!("expected last entry");
    };
    drop(iter);

    drop(fs.readdirplus(&root, first.cookie).await.unwrap());
    let mut resumed = fs.readdir(&root, last.cookie).await.unwrap();
    assert!(matches!(resumed.next().await, NextResult::Eof));
}

#[tokio::test]
async fn readdir_rejects_unknown_handle_without_consuming_cursor() {
    let (_dir, fs, root) = create_test_fs_with_files(&["first", "second"]).await;
    let mut iter = fs.readdir(&root, 0).await.unwrap();
    let NextResult::Ok(first) = iter.next().await else {
        panic!("expected first entry");
    };
    drop(iter);

    let unknown = FileHandleU64::new(u64::MAX);
    assert!(matches!(
        fs.readdir(&unknown, first.cookie).await,
        Err(nfsstat3::NFS3ERR_BADHANDLE)
    ));
    let mut resumed = fs.readdir(&root, first.cookie).await.unwrap();
    assert!(matches!(resumed.next().await, NextResult::Ok(_)));
}

#[tokio::test]
async fn test_cookie_validation_in_readdir() {
    let (_temp_dir, fs, root_handle) =
        create_test_fs_with_files(&["file1.txt", "file2.txt", "file3.txt"]).await;

    let mut iter1 = fs
        .readdir(&root_handle, 0)
        .await
        .expect("failed to create iterator");

    let mut entries = Vec::new();
    loop {
        match iter1.next().await {
            NextResult::Ok(entry) => {
                entries.push(entry);
            }
            NextResult::Eof => break,
            NextResult::Err(e) => panic!("Unexpected error: {e}"),
        }
    }

    assert!(!entries.is_empty(), "Should have at least some entries");

    if entries.len() > 1 {
        let cookie_from_consumed_iter = entries[0].cookie;
        assert!(
            fs.readdir(&root_handle, cookie_from_consumed_iter)
                .await
                .is_err(),
            "Should fail with BAD_COOKIE for consumed iterator cookie"
        );
    }

    let mut iter_partial = fs
        .readdir(&root_handle, 0)
        .await
        .expect("failed to create iterator");
    let first_entry = match iter_partial.next().await {
        NextResult::Ok(entry) => entry,
        NextResult::Eof => panic!("Expected at least one entry"),
        NextResult::Err(e) => panic!("Unexpected error: {e}"),
    };

    let resume_cookie = first_entry.cookie;
    drop(iter_partial);

    let mut iter2 = fs
        .readdir(&root_handle, resume_cookie)
        .await
        .expect("Should succeed with cached cookie");
    match iter2.next().await {
        NextResult::Ok(_) | NextResult::Eof => {}
        NextResult::Err(e) => panic!("Should not fail with cached cookie: {e}"),
    }

    let invalid_cookie = 999_999;
    assert!(
        fs.readdir(&root_handle, invalid_cookie).await.is_err(),
        "Should fail with BAD_COOKIE for invalid cookie"
    );
}

#[tokio::test]
async fn test_streaming_iteration() {
    let (_temp_dir, fs, root_handle) =
        create_test_fs_with_files(&["stream_file1.txt", "stream_file2.txt", "stream_file3.txt"])
            .await;

    let mut iter = fs
        .readdir(&root_handle, 0)
        .await
        .expect("failed to create iterator");
    let mut entries = Vec::new();

    loop {
        match iter.next().await {
            NextResult::Ok(entry) => entries.push(entry.name.clone()),
            NextResult::Eof => break,
            NextResult::Err(e) => panic!("Unexpected error during streaming: {e}"),
        }
    }

    assert!(!entries.is_empty(), "Should have streamed some entries");

    let mut iter2 = fs
        .readdir(&root_handle, 0)
        .await
        .expect("failed to create iterator");
    let mut entries2 = Vec::new();

    loop {
        match iter2.next().await {
            NextResult::Ok(entry) => entries2.push(entry.name.clone()),
            NextResult::Eof => break,
            NextResult::Err(e) => panic!("Unexpected error during streaming: {e}"),
        }
    }

    assert_eq!(entries, entries2, "Results should be consistent");
}

#[tokio::test]
async fn test_cookie_uniqueness() {
    let (_temp_dir, fs, root_handle) =
        create_test_fs_with_files(&["unique_file1.txt", "unique_file2.txt"]).await;

    let mut all_cookies = std::collections::HashSet::new();

    for _ in 0..3 {
        let mut iter = fs
            .readdir(&root_handle, 0)
            .await
            .expect("failed to create iterator");

        loop {
            match iter.next().await {
                NextResult::Ok(entry) => {
                    assert_ne!(entry.cookie, 0, "zero restarts a listing");
                    assert!(
                        all_cookies.insert(entry.cookie),
                        "Cookie {:#018x} is not unique! Already seen in previous iterator.",
                        entry.cookie
                    );
                }
                NextResult::Eof => break,
                NextResult::Err(e) => panic!("Unexpected error: {e}"),
            }
        }
    }

    assert_eq!(all_cookies.len(), 6);
}
