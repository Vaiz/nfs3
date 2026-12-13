#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc = include_str!("../README.md")]

mod context;
mod export_path;
mod mount_handlers;
pub(crate) mod nfs_ext;
mod nfs_handlers;
mod portmap_handlers;
mod rpcwire;

#[cfg(test)]
mod tests;

#[cfg(feature = "fs_util")]
#[cfg_attr(docsrs, doc(cfg(feature = "fs_util")))]
#[deprecated(
    note = "This module is deprecated. Please provide your own filesystem helpers to match your \
            backend's metadata and attribute semantics."
)]
pub mod fs_util;

pub mod tcp;
mod transaction_tracker;
pub(crate) mod units;
pub mod vfs;

#[cfg(feature = "memfs")]
#[cfg_attr(docsrs, doc(cfg(feature = "memfs")))]
pub mod memfs;

/// Re-export of `nfs3_types` for convenience
pub use nfs3_types;

/// Reexport for test purposes
#[doc(hidden)]
#[cfg(feature = "__test_reexports")]
pub mod test_reexports {
    use std::sync::Arc;

    use derive_where::derive_where;

    use crate::vfs::NfsFileSystem;

    /// Opaque connection context for integration tests.
    #[derive_where(Clone, Debug)]
    pub struct RPCContext<T: NfsFileSystem>(crate::context::RPCContext<T>);

    impl<T: NfsFileSystem + 'static> RPCContext<T> {
        /// Builds a loopback connection context for tests.
        ///
        /// # Errors
        ///
        /// Returns an error if querying FSINFO or validating the export path fails.
        pub async fn test_ctx(export_name: &str, vfs: Arc<T>) -> std::io::Result<Self> {
            crate::context::RPCContext::test_ctx(export_name, vfs)
                .await
                .map(Self)
        }

        /// Returns the wire handle for the root directory.
        #[must_use]
        pub fn root_dir(&self) -> nfs3_types::nfs3::nfs_fh3 {
            self.0.root_dir()
        }
    }

    pub async fn process_socket<IO, T>(
        socket: IO,
        context: RPCContext<T>,
    ) -> Result<(), anyhow::Error>
    where
        IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + 'static,
        T: NfsFileSystem + 'static,
    {
        crate::tcp::process_socket(socket, context.0, None).await
    }
}
