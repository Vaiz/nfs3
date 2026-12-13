use std::io;

use nfs3_types::mount::{MNTPATHLEN, dirpath};
use nfs3_types::xdr_codec::BoundedOpaque;

/// A normalized, UTF-8 export path within the MOUNT protocol's byte limit.
#[derive(Clone, Debug)]
pub(crate) struct ExportPath(dirpath<'static>);

impl ExportPath {
    pub(crate) const ROOT: Self = Self(dirpath(BoundedOpaque::from_array(b"/")));

    /// Trims leading and trailing `/` and prepends one `/`, so `""` and `"/"` become `/`.
    /// Returns [`io::ErrorKind::InvalidInput`] if the result exceeds [`MNTPATHLEN`] bytes.
    pub(crate) fn try_new(name: &str) -> io::Result<Self> {
        let path = format!("/{}", name.trim_matches('/'));
        let len = path.len();
        BoundedOpaque::try_from_bytes(path.into())
            .map(|data| Self(dirpath(data)))
            .map_err(|_too_long| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "export path is {len} bytes after normalization; maximum is {MNTPATHLEN}"
                    ),
                )
            })
    }

    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0.0).expect("ExportPath is constructed from UTF-8")
    }

    pub(crate) fn to_dirpath(&self) -> dirpath<'static> {
        self.0.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_paths_and_preserves_wire_bytes() {
        for (name, expected) in [("/", "/"), ("", "/"), ("///", "/"), ("a/", "/a")] {
            let path = ExportPath::try_new(name).unwrap();
            assert_eq!(path.as_str(), expected);
            assert_eq!(path.to_dirpath().0.as_ref(), expected.as_bytes());
        }
    }

    #[test]
    fn enforces_the_normalized_byte_limit() {
        let name = "a".repeat(1023);
        let path = ExportPath::try_new(&name).unwrap();
        assert_eq!(path.as_str(), format!("/{name}"));

        let error = ExportPath::try_new(&"a".repeat(1024)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            error.to_string(),
            "export path is 1025 bytes after normalization; maximum is 1024"
        );
    }
}
