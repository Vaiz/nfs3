use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use bytes::Bytes;
use nfs3_types::nfs3::{
    FSINFO3resok, GETATTR3args, GETATTR3res, NFS_PROGRAM, PROGRAM, fattr3, filename3, nfspath3,
    nfsstat3,
};
use nfs3_types::rpc::{
    RPC_VERSION_2, accept_stat_data, accepted_reply, call_body, msg_body, opaque_auth, reply_body,
    rpc_msg,
};
use nfs3_types::xdr_codec::{Encoder, Pack, Unpack};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::Barrier;
use tokio::time::timeout;

use crate::memfs::{MemFs, MemFsConfig};
use crate::rpcwire::messages::RpcRecordReader;
use crate::tcp::{Builder, NFSTcp};
use crate::vfs::handle::FileHandleConverter;
use crate::vfs::{FileHandleU64, NfsReadFileSystem, ReadDirPlusIterator};

struct BlockingGetattr {
    fs: MemFs,
    all_entered: Arc<Barrier>,
}

impl NfsReadFileSystem for BlockingGetattr {
    type Handle = FileHandleU64;

    fn root_dir(&self) -> Self::Handle {
        self.fs.root_dir()
    }

    async fn lookup(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
    ) -> Result<Self::Handle, nfsstat3> {
        self.fs.lookup(dirid, filename).await
    }

    async fn getattr(&self, id: &Self::Handle) -> Result<fattr3, nfsstat3> {
        self.all_entered.wait().await;
        self.fs.getattr(id).await
    }

    async fn read(
        &self,
        id: &Self::Handle,
        offset: u64,
        count: u32,
    ) -> Result<(Bytes, bool), nfsstat3> {
        self.fs.read(id, offset, count).await
    }

    async fn readdirplus(
        &self,
        dirid: &Self::Handle,
        cookie: u64,
    ) -> Result<impl ReadDirPlusIterator<Self::Handle>, nfsstat3> {
        self.fs.readdirplus(dirid, cookie).await
    }

    async fn readlink(&self, id: &Self::Handle) -> Result<nfspath3<'_>, nfsstat3> {
        self.fs.readlink(id).await
    }

    async fn fsinfo(&self, root_fileid: &Self::Handle) -> Result<FSINFO3resok, nfsstat3> {
        self.fs.fsinfo(root_fileid).await
    }
}

#[tokio::test]
async fn pipelines_64_rpcs_on_one_connection() -> anyhow::Result<()> {
    const CALL_COUNT: u32 = 64;
    const GENERATION: u64 = 1;
    const DEADLINE: Duration = Duration::from_secs(5);

    let all_entered = Arc::new(Barrier::new(CALL_COUNT as usize + 1));
    let fs = MemFs::new(MemFsConfig::default()).expect("create test filesystem");
    let args = GETATTR3args {
        object: FileHandleConverter::with_generation_number(GENERATION).fh_to_nfs(&fs.root_dir()),
    };
    let listener = Builder::new()
        .read_only_filesystem(BlockingGetattr {
            fs,
            all_entered: Arc::clone(&all_entered),
        })
        .generation_number(GENERATION)
        .bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await?;
    let addr = SocketAddr::new(listener.get_listen_ip(), listener.get_listen_port());

    let client = async {
        let mut socket = TcpStream::connect(addr).await?;
        for xid in 0..CALL_COUNT {
            let request = rpc_msg {
                xid,
                body: msg_body::CALL(call_body {
                    rpcvers: RPC_VERSION_2,
                    prog: PROGRAM,
                    vers: 3,
                    proc: NFS_PROGRAM::NFSPROC3_GETATTR as u32,
                    cred: opaque_auth::default(),
                    verf: opaque_auth::default(),
                }),
            };
            let mut out = Encoder::new(request.packed_size() + args.packed_size());
            request.pack(&mut out)?;
            args.pack(&mut out)?;
            socket.write_all_buf(&mut out.finish_record()?).await?;
        }

        // No GETATTR can return until every request reaches the VFS.
        timeout(DEADLINE, all_entered.wait())
            .await
            .context("64 GETATTR calls did not reach the VFS before replies were released")?;

        let mut reader = RpcRecordReader::new(socket, None);
        let mut outstanding: BTreeSet<_> = (0..CALL_COUNT).collect();
        timeout(DEADLINE, async {
            while !outstanding.is_empty() {
                let mut record = reader.read_record().await?.context("missing RPC reply")?;
                let reply = rpc_msg::unpack(&mut record)?;
                ensure!(
                    outstanding.remove(&reply.xid),
                    "unexpected XID {}",
                    reply.xid
                );
                ensure!(
                    matches!(
                        reply.body,
                        msg_body::REPLY(reply_body::MSG_ACCEPTED(accepted_reply {
                            reply_data: accept_stat_data::SUCCESS,
                            ..
                        }))
                    ),
                    "RPC rejected for XID {}",
                    reply.xid
                );
                ensure!(matches!(
                    GETATTR3res::unpack(&mut record)?,
                    GETATTR3res::Ok(_)
                ));
            }
            Ok(())
        })
        .await
        .context("timed out reading pipelined replies")?
    };

    tokio::select! {
        result = client => result,
        result = listener.handle_forever() => {
            result.context("listener failed")?;
            anyhow::bail!("listener exited unexpectedly");
        }
    }
}
