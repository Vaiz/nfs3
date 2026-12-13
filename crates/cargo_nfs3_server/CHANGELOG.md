# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.1](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.3.0...cargo-nfs3-server-v0.3.1) - 2026-12-13

### Fixed

- *(cargo_nfs3_server)* close symlink-parent traversal across mirror operations ([#234](https://github.com/Vaiz/nfs3/pull/234))
- *(server)* remove impossible error paths ([#225](https://github.com/Vaiz/nfs3/pull/225))

### Other

- *(cargo_nfs3_server)* collapse cold-miss OpenFile blocking hops ([#232](https://github.com/Vaiz/nfs3/pull/232))
- *(cargo-nfs3-server)* batch readdir I/O and bound iterator cache ([#231](https://github.com/Vaiz/nfs3/pull/231))
- *(cargo-nfs3-server)* eliminate SymbolsCache write-lock contention and blocking I/O ([#230](https://github.com/Vaiz/nfs3/pull/230))
- *(cargo-nfs3-server)* honor WRITE stability and implement COMMIT ([#227](https://github.com/Vaiz/nfs3/pull/227))
- *(cargo-nfs3-server)* cache read-write mirror file handles ([#226](https://github.com/Vaiz/nfs3/pull/226))
- *(cargo-nfs3-server)* cache read-only mirror file handles ([#223](https://github.com/Vaiz/nfs3/pull/223))

## [0.3.0](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.2.3...cargo-nfs3-server-v0.3.0) - 2026-12-06

### Changed

- Keep the minimum supported Rust version at 1.88 when building from source ([#218](https://github.com/Vaiz/nfs3/pull/218)).
- Use the bytes-based codec with shared READ/WRITE payloads and vectored I/O ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- Limit incoming RPC records to 16 MiB in `--memfs` mode and 2 GiB in directory mode, with at most 256 fragments in either mode ([#185](https://github.com/Vaiz/nfs3/pull/185), [#211](https://github.com/Vaiz/nfs3/pull/211)).

### Fixed

- Preserve MirrorFS directory cookie continuation after read-ahead ([#217](https://github.com/Vaiz/nfs3/pull/217)).
- Apply requested attributes when creating directories ([#215](https://github.com/Vaiz/nfs3/pull/215)).
- Preserve existing file contents on unchecked create unless truncation is requested ([#212](https://github.com/Vaiz/nfs3/pull/212)).
- Synchronize each MirrorFS write to stable storage before returning `FILE_SYNC` ([#201](https://github.com/Vaiz/nfs3/pull/201)).
- Cap NFS READ counts before accessing the filesystem ([#189](https://github.com/Vaiz/nfs3/pull/189)).
- Keep listening after recoverable TCP accept errors ([#203](https://github.com/Vaiz/nfs3/pull/203)).
- Return `NFS3ERR_ROFS` for MKNOD and LINK in read-only mode ([#207](https://github.com/Vaiz/nfs3/pull/207)).

## [0.2.3](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.2.2...cargo-nfs3-server-v0.2.3) - 2026-10-21

### Other

- update Cargo.lock dependencies

## [0.2.2](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.2.1...cargo-nfs3-server-v0.3.0) - 2026-04-13

### Fixed

- add support for `commit` command. It always succeeds for existing files since current implementation doesn't support unstable writes ([#147](https://github.com/Vaiz/nfs3/pull/147), [issue #145](https://github.com/Vaiz/nfs3/issues/145))

## [0.2.1](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.2.0...cargo-nfs3-server-v0.2.1) - 2026-03-31

### Fixed

- *(nfs3_server)* downgrade lookup ENOENT to debug level ([#143](https://github.com/Vaiz/nfs3/pull/143))
- *(nfs3_server)* allow execution of files from read-only filesystems ([#142](https://github.com/Vaiz/nfs3/pull/142))

## [0.2.0](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.1.0...cargo-nfs3-server-v0.2.0) - 2026-02-14

### Other

- [**breaking**] bump msrv to 1.88 ([#132](https://github.com/Vaiz/nfs3/pull/132))

## [0.0.1](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.1.0-alpha.2...cargo-nfs3-server-v0.0.1) - 2025-06-29

### Changes

- re-export nfs3_types from nfs3_server and nfs3_client crates ([#94](https://github.com/Vaiz/nfs3/pull/94))
- fix new clippy issues from recent Rust update ([#97](https://github.com/Vaiz/nfs3/pull/97))
- drop xdr-codec dependency ([#98](https://github.com/Vaiz/nfs3/pull/98))

## [0.1.0-alpha.2](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.1.0-alpha.1...cargo-nfs3-server-v0.1.0-alpha.2) - 2025-06-15

### Changes

- MemFs now supports `rename` and `create_exclusive`
