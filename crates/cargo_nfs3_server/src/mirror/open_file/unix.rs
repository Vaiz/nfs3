use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::Path;

use super::{OpenedWriteFile, open_write_with_options};

pub(super) fn open_regular_write_file(
    path: &Path,
    _link_meta: &Metadata,
) -> io::Result<Option<OpenedWriteFile>> {
    let opened = open_write_with_options(path, OpenOptions::new())?;
    let recheck = std::fs::symlink_metadata(path)?;
    if !opened.metadata.is_file() {
        return Ok(None);
    }
    let file_identity = FileIdentity::from_metadata(&opened.metadata);
    if !recheck.file_type().is_file()
        || !FileIdentity::from_metadata(&recheck).same_inode(&file_identity)
    {
        return Ok(None);
    }
    Ok(Some(opened))
}

pub(super) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

pub(super) fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct FileIdentity {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    ctime: i64,
    ctime_nsec: i64,
}

impl FileIdentity {
    pub(super) fn from_metadata(metadata: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;

        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        }
    }

    const fn same_inode(&self, other: &Self) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }

    pub(super) const fn same_file_and_permissions(&self, other: &Self) -> bool {
        self.same_inode(other)
            && self.mode == other.mode
            && self.uid == other.uid
            && self.gid == other.gid
    }
}
