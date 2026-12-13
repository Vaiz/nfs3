use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::Arc;

use derive_where::derive_where;
use tokio::sync::mpsc;

use crate::export_path::ExportPath;
use crate::transaction_tracker::TransactionTracker;
use crate::vfs::NfsFileSystem;
use crate::vfs::handle::FileHandleConverter;

/// Shared state for RPC handlers on one connection.
#[derive_where(Clone, Debug)]
pub(crate) struct RPCContext<T: NfsFileSystem>(Arc<ConnectionContext<T>>);

impl<T: NfsFileSystem> RPCContext<T> {
    pub(crate) fn new(
        local_port: u16,
        client_addr: SocketAddr,
        vfs: Arc<T>,
        mount_signal: Option<mpsc::Sender<bool>>,
        export_path: ExportPath,
        read_limit: u32,
        file_handle_converter: FileHandleConverter,
    ) -> Self {
        Self(Arc::new(ConnectionContext {
            local_port,
            client_addr,
            vfs,
            mount_signal,
            export_path,
            transactions: TransactionTracker::new(),
            read_limit,
            file_handle_converter,
        }))
    }
}

#[cfg(any(all(test, feature = "memfs"), feature = "__test_reexports"))]
impl<T: NfsFileSystem + 'static> RPCContext<T> {
    /// Builds a loopback connection context for tests.
    pub(crate) async fn test_ctx(export_name: &str, vfs: Arc<T>) -> std::io::Result<Self> {
        let read_limit = root_read_limit(&*vfs).await?;
        Ok(Self::new(
            2049,
            SocketAddr::from(([127, 0, 0, 1], 0)),
            vfs,
            None,
            ExportPath::try_new(export_name)?,
            read_limit,
            FileHandleConverter::new(),
        ))
    }

    /// Returns the wire handle for the root directory.
    #[cfg(feature = "__test_reexports")]
    pub(crate) fn root_dir(&self) -> nfs3_types::nfs3::nfs_fh3 {
        self.file_handle_converter.fh_to_nfs(&self.vfs.root_dir())
    }
}

impl<T: NfsFileSystem> Deref for RPCContext<T> {
    type Target = ConnectionContext<T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The dereference target of the shared RPC context.
#[derive_where(Debug)]
pub(crate) struct ConnectionContext<T: NfsFileSystem> {
    pub(crate) local_port: u16,
    pub(crate) client_addr: SocketAddr,
    #[derive_where(skip(Debug))]
    pub(crate) vfs: Arc<T>,
    pub(crate) mount_signal: Option<mpsc::Sender<bool>>,
    pub(crate) export_path: ExportPath,
    #[derive_where(skip(Debug))]
    pub(crate) transactions: TransactionTracker,
    pub(crate) read_limit: u32,
    #[derive_where(skip(Debug))]
    pub(crate) file_handle_converter: FileHandleConverter,
}

pub(crate) async fn root_read_limit(vfs: &impl NfsFileSystem) -> std::io::Result<u32> {
    vfs.fsinfo(&vfs.root_dir())
        .await
        .map(|info| info.rtmax)
        .map_err(|status| std::io::Error::other(format!("root FSINFO failed: {status}")))
}
