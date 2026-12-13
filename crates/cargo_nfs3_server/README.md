# cargo-nfs3-server

`cargo-nfs3-server` is a simple and easy-to-deploy NFSv3 server designed for quick file transfers. Whether you need to share files temporarily or test NFSv3 functionality, this tool provides a lightweight and straightforward solution.

## Features
- **Quick Setup**: Start serving files with minimal configuration.
- **In-Memory Filesystem**: Option to use an in-memory filesystem for temporary file storage.
- **Read-Only Mode**: Serve files in a read-only mode for added safety.

## Limitations
- **Not Production-Ready**: This server is not designed for long-term or production use. Running it 24/7 may lead to unexpected issues.
- **No Security**: NFSv3 is an insecure protocol. All data transmitted is unencrypted and vulnerable to interception.

The CLI caps incoming RPC records at **16 MiB** with `--memfs` and **2 GiB** for
directory exports, whether read-only or writable. The cap counts the combined
payload across all fragments of a record, excluding fragment markers. The server
closes the connection if a record exceeds the cap.

The CLI serves at most **1 MiB** per NFS READ request, as reported by FSINFO.
Clients can continue a partial read at the next offset.

Directory exports retain up to **20** idle directory listing cursors per
directory and **256** total. Continuation cookies expire after **60 seconds**
of idle time or sooner if their cursors are evicted. A client receiving
`NFS3ERR_BAD_COOKIE` can restart the listing with cookie zero.

Directory exports cache read-only and read-write handles to regular files.
A write can upgrade a read-only handle, and writes through it refresh the
metadata used to validate reuse. On Unix, validation compares device, inode,
permissions, ownership, and status-change time. Windows uses a best-effort
metadata comparison that does not detect ACL-only changes.

`READ` follows symlinks to regular files but rejects special files, including
FIFOs. Unchecked `CREATE` does not open existing special files or symlinks.

`UNSTABLE` writes through cached write handles defer syncing to disk until
`COMMIT`. `DATA_SYNC`, `FILE_SYNC`, and uncached writes sync immediately.
`COMMIT` flushes the whole file. After a sync failure, later writes to that
path sync immediately (`FILE_SYNC`), and later `COMMIT`s return `NFS3ERR_IO`
until the server removes, overwrites (via `RENAME`), exclusively creates, or
truncates the path via `CREATE` with size 0, or the server restarts. Renaming a
source path moves its failure records to the destination. On Unix, renaming
between hard links to the same inode is a no-op and leaves both paths' records
unchanged.

After a write handle is evicted, writeback errors from it may go unreported.
Without a cached write handle, `COMMIT` can fail with `NFS3ERR_ACCES` on a file
changed to mode `0444`, or `NFS3ERR_NOENT` if the path was renamed away.

On Unix, a cached write handle can cause local execution of the file to fail
with `ETXTBSY`. On Linux, it also delays `IN_CLOSE_WRITE` notifications. On Windows,
opens without write sharing can fail while a write handle is open, and either
kind of handle can block exclusive opens, directory renames, or deletion followed
by recreation without POSIX delete semantics. These effects can persist as long
as reads and writes keep a handle active. The **120-second** idle timeout and
periodic cleanup can leave a handle open for about 180 seconds after its last use,
or longer if an operation is still in progress.

## Usage

### Installation

To use `cargo-nfs3-server`, ensure you have Rust installed. Then run cargo install

```bash
cargo install cargo-nfs3-server
```

### Running the Server
You can start the server with the following command:

```bash
cargo-nfs3-server --path <directory-to-serve> --bind-ip <ip-address> --bind-port <port>
```

#### Example:
```bash
cargo-nfs3-server --path ./shared --bind-ip 0.0.0.0 --bind-port 11111
```

### Options
- `--path`: Path to the directory to serve (required unless using `--memfs`).
- `--bind-ip`: Numeric IPv4 or IPv6 address to bind the server to (default: `0.0.0.0`).
- `--bind-port`: Port to bind the server to (default: `11111`).
- `--readonly`: Serve the directory as read-only.
- `--memfs`: Use an in-memory filesystem instead of a directory.
- `--log-level`: Set the log level (`error`, `warn`, `info`, `debug`, `trace`).
- `--log-file`: Path to a file for logging output.
- `--quiet`: Disable console logging.
