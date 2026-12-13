# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.12.1](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.12.0...nfs3_server-v0.12.1) - 2026-12-13

### Fixed

- *(server)* remove impossible error paths ([#225](https://github.com/Vaiz/nfs3/pull/225))

### Other

- Bump windows-sys from 0.61.2 to 0.101.0 ([#221](https://github.com/Vaiz/nfs3/pull/221))

## [0.12.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.11.1...nfs3_server-v0.12.0) - 2026-12-06

### Added

- Typed `tcp::Builder` with filesystem selection, export path, generation number, and an optional incoming RPC record size limit ([#181](https://github.com/Vaiz/nfs3/pull/181), [#184](https://github.com/Vaiz/nfs3/pull/184)).
- `FileHandleBytes` for borrowed or owned bounded file handle representations ([#191](https://github.com/Vaiz/nfs3/pull/191)).
- UUID file handle example ([#213](https://github.com/Vaiz/nfs3/pull/213)).

### Changed

- [**breaking**] `NfsReadFileSystem::read` returns `Bytes` instead of `Vec<u8>`, and `NfsFileSystem::write` takes owned `Bytes` instead of `&[u8]`, enabling shared READ/WRITE payloads ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- [**breaking**] `FileHandle::as_bytes` returns `FileHandleBytes<'_>` instead of `&[u8]`. Adapt custom handle implementations to the bounded representation ([#191](https://github.com/Vaiz/nfs3/pull/191)).
- [**breaking**] `NfsFileSystem::mkdir` receives the requested `sattr3` attributes; update filesystem implementations to accept and apply them ([#215](https://github.com/Vaiz/nfs3/pull/215)).
- [**breaking**] Upgrade to `nfs3_types` 0.6.0 with its bytes-based codec and bounded RPC/MOUNT fields. See the [types changelog](../nfs3_types/CHANGELOG.md#060---2026-12-06) for migration details.
- Keep the minimum supported Rust version at 1.88 ([#218](https://github.com/Vaiz/nfs3/pull/218)).
- Deprecate legacy TCP listener constructors in favor of `tcp::Builder` ([#184](https://github.com/Vaiz/nfs3/pull/184)).
- Deprecate `fs_util`; filesystem backends should supply helpers appropriate to their storage and platform ([#216](https://github.com/Vaiz/nfs3/pull/216)).
- Read RPC records directly from TCP sockets and send encoded records with vectored I/O ([#182](https://github.com/Vaiz/nfs3/pull/182), [#187](https://github.com/Vaiz/nfs3/pull/187)).

### Fixed

- Pass requested attributes to MKDIR implementations ([#215](https://github.com/Vaiz/nfs3/pull/215)).
- Reject RPC records with more than 256 fragments ([#211](https://github.com/Vaiz/nfs3/pull/211)).
- Return `NFS3ERR_ROFS` for MKNOD and LINK on read-only filesystems ([#207](https://github.com/Vaiz/nfs3/pull/207)).
- Keep the TCP listener running after recoverable accept errors ([#203](https://github.com/Vaiz/nfs3/pull/203)).
- Cap NFS READ counts using the export's FSINFO before calling the VFS ([#189](https://github.com/Vaiz/nfs3/pull/189)).
- Validate normalized export paths before binding, and reject malformed or oversized authentication data ([#191](https://github.com/Vaiz/nfs3/pull/191)).

## [0.11.1](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.11.0...nfs3_server-v0.11.1) - 2026-10-21

### Added

- *(nfs3_server)* let NfsReadFileSystem refuse callers by credential ([#169](https://github.com/Vaiz/nfs3/pull/169))

### Fixed

- clippy warnings ([#168](https://github.com/Vaiz/nfs3/pull/168))

## [0.11.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.10.2...nfs3_server-v0.11.0) - 2026-04-13

### Added

- *(nfs3_server)* [**breaking**] add support for unstable writes/commit in NfsFileSystem trait ([#147](https://github.com/Vaiz/nfs3/pull/147))

## [0.10.2](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.10.1...nfs3_server-v0.10.2) - 2026-03-31

### Fixed

- *(nfs3_server)* downgrade lookup ENOENT to debug level ([#143](https://github.com/Vaiz/nfs3/pull/143))
- *(nfs3_server)* allow execution of files from read-only filesystems ([#142](https://github.com/Vaiz/nfs3/pull/142))

## [0.10.1](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.10.0...nfs3_server-v0.10.1) - 2026-03-24

### Added

- add custom generation number support for clustered NFS servers ([#137](https://github.com/Vaiz/nfs3/pull/137))

## [0.10.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.9.0...nfs3_server-v0.10.0) - 2026-02-14

### Other

- [**breaking**] bump msrv to 1.88 ([#132](https://github.com/Vaiz/nfs3/pull/132))

## [0.9.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.8.0...nfs3_server-v0.9.0) - 2025-12-24

### Added

- [**breaking**] gate fs_util module behind feature flag ([#123](https://github.com/Vaiz/nfs3/pull/123))

## [0.8.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.7.0...nfs3_server-v0.8.0) - 2025-07-26

### Changes

- [**breaking**] remove nfs_fh3 from Iterator trait ([#108](https://github.com/Vaiz/nfs3/pull/108))
- [**breaking**] remove duplicated reexports ([#111](https://github.com/Vaiz/nfs3/pull/111))
- implement additional traits for nfs types ([#106](https://github.com/Vaiz/nfs3/pull/106))
- enable future_not_send lint ([#109](https://github.com/Vaiz/nfs3/pull/109))

## [0.7.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.6.0...nfs3_server-v0.7.0) - 2025-06-29

### Changes

- [**breaking**] pass arguments by reference ([#99](https://github.com/Vaiz/nfs3/pull/99))
- [**breaking**] drop xdr-codec dependency ([#98](https://github.com/Vaiz/nfs3/pull/98))
- re-export nfs3_types from nfs3_server and nfs3_client crates ([#94](https://github.com/Vaiz/nfs3/pull/94))
- fix new clippy issues from recent Rust update ([#97](https://github.com/Vaiz/nfs3/pull/97))

## [0.6.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.5.0...nfs3_server-v0.6.0) - 2025-06-15

### Added

- [**breaking**] add createverf parameter to `NfsFileSystem::create_exclusive` method ([#90](https://github.com/Vaiz/nfs3/pull/90))
- implement rename for MemFs ([#91](https://github.com/Vaiz/nfs3/pull/91))
- set MSRV to 1.85 ([#85](https://github.com/Vaiz/nfs3/pull/85))

## [0.5.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.4.1...nfs3_server-v0.5.0) - 2025-04-27

### Added

- [**breaking**] add FileHandle trait ([#76](https://github.com/Vaiz/nfs3/pull/76))
- [**breaking**] split NFSFileSystem trait into two ([#75](https://github.com/Vaiz/nfs3/pull/75))
- [**breaking**] remove async_trait dependency ([#70](https://github.com/Vaiz/nfs3/pull/70))

## [0.4.1](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.4.0...nfs3_server-v0.4.1) - 2025-04-13

### Changes

- improve transaction tracker performance ([#58](https://github.com/Vaiz/nfs3/pull/58))
- major rework of nfs3_server request handlers ([#69](https://github.com/Vaiz/nfs3/pull/69))
- return `GARBAGE_ARGS` if RPC request cannot be parsed ([#63](https://github.com/Vaiz/nfs3/pull/63))
- apply new clippy rules ([#64](https://github.com/Vaiz/nfs3/pull/64))

## [0.4.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.3.0...nfs3_server-v0.4.0) - 2025-03-23

### Changes

- add iterator traits for readdir, readdirplus methods ([#54](https://github.com/Vaiz/nfs3/pull/54))
- fix readdir implementation
- add memfs implementation
- add tests for readdir and readdirplus ([#52](https://github.com/Vaiz/nfs3/pull/52))

## [0.3.0](https://github.com/Vaiz/nfs3/compare/nfs3_server-v0.2.0...nfs3_server-v0.3.0) - 2025-03-02

### Changes

- [**breaking**] update to Rust 2024 ([#32](https://github.com/Vaiz/nfs3/pull/32))
- reimplement readdirplus function ([#34](https://github.com/Vaiz/nfs3/pull/34))
- remove xdr_codec dependency ([#33](https://github.com/Vaiz/nfs3/pull/33))
- test basic functionality ([#37](https://github.com/Vaiz/nfs3/pull/37))
- add nfs3_tests crate ([#35](https://github.com/Vaiz/nfs3/pull/35))
- update formatting rules ([#30](https://github.com/Vaiz/nfs3/pull/30))

## [0.1.0](https://github.com/Vaiz/nfs3/releases/tag/nfs3_server-v0.1.0) - 2025-02-09

### Changes

- remove xdrgen module ([#6](https://github.com/Vaiz/nfs3/pull/6))
- update docs ([#5](https://github.com/Vaiz/nfs3/pull/5))
- move dependencies to workspace level ([#4](https://github.com/Vaiz/nfs3/pull/4))
- split into smaller crates, rewrite XDR encoding ([#5](https://github.com/Vaiz/nfs3/pull/5))
