# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/Vaiz/nfs3/compare/cargo-nfs3-server-v0.2.3...cargo-nfs3-server-v0.3.0) - 2026-12-06

### Added

- [**breaking**] bytes-based XDR codec with shared READ/WRITE payloads ([#187](https://github.com/Vaiz/nfs3/pull/187))
- simplify standard trait implementations with derive-where ([#188](https://github.com/Vaiz/nfs3/pull/188))
- *(nfs3_server)* add a typed TCP listener builder ([#184](https://github.com/Vaiz/nfs3/pull/184))

### Fixed

- *(nfs3_server_server)* MirrorFS directory cookie continuation after read-ahead ([#217](https://github.com/Vaiz/nfs3/pull/217))
- *(nfs3_server)* pass sattr3 to MKDIR ([#215](https://github.com/Vaiz/nfs3/pull/215))
- preserve MirrorFS file contents on unchecked create ([#212](https://github.com/Vaiz/nfs3/pull/212))
- *(cli)* sync MirrorFS writes before reporting FILE_SYNC ([#201](https://github.com/Vaiz/nfs3/pull/201))
- cap NFS READ counts before calling the VFS ([#189](https://github.com/Vaiz/nfs3/pull/189))
- cap incoming RPC records in the CLI and server examples ([#185](https://github.com/Vaiz/nfs3/pull/185))
- apply recommended Clippy lints workspace-wide ([#177](https://github.com/Vaiz/nfs3/pull/177))

### Other

- lower production MSRV to Rust 1.88 ([#218](https://github.com/Vaiz/nfs3/pull/218))
- *(nfs3_server)* deprecate filesystem utilities ([#216](https://github.com/Vaiz/nfs3/pull/216))
- [**breaking**] bump MSRV to Rust 1.95 ([#171](https://github.com/Vaiz/nfs3/pull/171))

### Fixed

- MirrorFS synchronizes each write to stable storage before returning `FILE_SYNC`.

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
