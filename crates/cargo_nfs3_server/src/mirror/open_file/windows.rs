use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
pub(in crate::mirror) use std::os::windows::fs::symlink_file as create_symlink_blocking;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use super::{OpenedWriteFile, open_write_with_options};

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

pub(super) const fn same_inode(_a: &Metadata, _b: &Metadata) -> bool {
    false
}

pub(super) fn open_read_file(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub(super) fn open_for_create(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(ErrorKind::AlreadyExists.into());
    }
    Ok(file)
}

pub(super) fn open_regular_write_file(
    path: &Path,
    link_meta: &Metadata,
) -> io::Result<Option<OpenedWriteFile>> {
    if link_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(None);
    }
    let mut options = OpenOptions::new();
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let opened = open_write_with_options(path, options)?;
    Ok((opened.metadata.file_type().is_file()
        && opened.metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        .then_some(opened))
}

pub(super) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

pub(super) fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;

    let mut total = 0;
    while total < buf.len() {
        match file.seek_write(&buf[total..], offset + total as u64) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => total += n,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct FileIdentity {
    creation_time: u64,
    last_write_time: u64,
    file_size: u64,
    file_attributes: u32,
}

impl FileIdentity {
    pub(super) fn from_metadata(metadata: &Metadata) -> Self {
        use std::os::windows::fs::MetadataExt;

        Self {
            creation_time: metadata.creation_time(),
            last_write_time: metadata.last_write_time(),
            file_size: metadata.file_size(),
            file_attributes: metadata.file_attributes(),
        }
    }

    pub(super) const fn same_file_and_permissions(&self, other: &Self) -> bool {
        self.creation_time == other.creation_time && self.file_attributes == other.file_attributes
    }
}
