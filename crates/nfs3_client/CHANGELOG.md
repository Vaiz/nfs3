# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.10.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.9.1...nfs3_client-v0.10.0) - 2026-12-06

### Added

- `AsyncRead::async_read_exact_buf` for reading into `BytesMut`, and `AsyncWrite::async_write_vectored` for vectored output ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- `Debug` implementations for client and connection types no longer require `IO: Debug` ([#188](https://github.com/Vaiz/nfs3/pull/188)).

### Changed

- [**breaking**] `AsyncWrite::async_write_all` takes a mutable `Buf` rather than a byte slice. Update call sites and custom overrides; the new buffer-read and vectored-write methods have default implementations ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- [**breaking**] Remove `RpcError::FragmentedReply`; fragmented replies are now reassembled. Replace `RpcError::NotFullyParsed { buf, pos }` with `{ remaining: Bytes }` ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- [**breaking**] Add `RpcError::ConnectionUnusable`; update exhaustive error matches ([#204](https://github.com/Vaiz/nfs3/pull/204)).
- [**breaking**] Upgrade to `nfs3_types` 0.6.0 with its bytes-based codec and checked RPC authentication/MOUNT constructors. See the [types changelog](../nfs3_types/CHANGELOG.md#060---2026-12-06) for migration details.
- [**breaking**] Raise the minimum supported Rust version to 1.95 ([#171](https://github.com/Vaiz/nfs3/pull/171)).

### Fixed

- Reject RPC records with more than 256 fragments ([#211](https://github.com/Vaiz/nfs3/pull/211)).
- Refuse connection reuse after interrupted or cancelled RPC I/O, preventing reply/request desynchronization ([#204](https://github.com/Vaiz/nfs3/pull/204)).
- Update dependencies to remediate advisories ([#173](https://github.com/Vaiz/nfs3/pull/173)).

## [0.9.1](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.9.0...nfs3_client-v0.9.1) - 2026-10-21

### Other

- updated the following local packages: nfs3_types

## [0.9.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.8.0...nfs3_client-v0.9.0) - 2026-05-24

### Added

- *(nfs3_client)* add is_connection_reusable method to error types ([#162](https://github.com/Vaiz/nfs3/pull/162))
- *(nfs3_client)* [**breaking**] add prot param to PortmapperClient::getport ([#161](https://github.com/Vaiz/nfs3/pull/161))
- *(nfs3_client)* [**breaking**] split error type into more specific errors ([#159](https://github.com/Vaiz/nfs3/pull/159))

## [0.8.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.7.0...nfs3_client-v0.8.0) - 2026-02-14

### Added

- *(nfs3_client)* replace rand with fastrand ([#134](https://github.com/Vaiz/nfs3/pull/134))

### Other

- [**breaking**] bump msrv to 1.88 ([#132](https://github.com/Vaiz/nfs3/pull/132))

## [0.7.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.6.0...nfs3_client-v0.7.0) - 2025-07-26

### Changes

- enable future_not_send lint ([#109](https://github.com/Vaiz/nfs3/pull/109))

## [0.6.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.5.0...nfs3_client-v0.6.0) - 2025-07-19

### Added

- [**breaking**] add support for smol runtime ([#104](https://github.com/Vaiz/nfs3/pull/104))

## [0.5.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.4.2...nfs3_client-v0.5.0) - 2025-06-29

### Changes

- [**breaking**] pass arguments by reference ([#99](https://github.com/Vaiz/nfs3/pull/99))
- [**breaking**] drop xdr-codec dependency ([#98](https://github.com/Vaiz/nfs3/pull/98))
- re-export nfs3_types from nfs3_server and nfs3_client crates ([#94](https://github.com/Vaiz/nfs3/pull/94))
- fix new clippy issues from recent Rust update ([#97](https://github.com/Vaiz/nfs3/pull/97))

## [0.4.2](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.4.1...nfs3_client-v0.4.2) - 2025-06-15

### Changes

- set MSRV to 1.85 ([#85](https://github.com/Vaiz/nfs3/pull/85))

## [0.4.1](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.4.0...nfs3_client-v0.4.1) - 2025-04-27

### Changes

- update dependencies

## [0.4.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.3.0...nfs3_client-v0.4.0) - 2025-04-13

### Changes

- make nfs3_client operations work with default tokio scheduler ([#68](https://github.com/Vaiz/nfs3/pull/68))
- apply new clippy rules ([#65](https://github.com/Vaiz/nfs3/pull/65))

## [0.3.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.2.0...nfs3_client-v0.3.0) - 2025-03-23

### Changes

- connect to nfs share from privileged ports by default ([#55](https://github.com/Vaiz/nfs3/pull/55))
- allow to set credentials and verifier for RPC connection
- fix tokio features
- add new examples: download_folder and ls ([#57](https://github.com/Vaiz/nfs3/pull/57))

## [0.2.0](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.1.1...nfs3_client-v0.2.0) - 2025-03-02

### Changes

- fix ACCESS3res type ([#36](https://github.com/Vaiz/nfs3/pull/36))
- [**breaking**] update to Rust 2024 ([#32](https://github.com/Vaiz/nfs3/pull/32))

## [0.1.1](https://github.com/Vaiz/nfs3/compare/nfs3_client-v0.1.0...nfs3_client-v0.1.1) - 2025-02-23

### Changes

- enable net feature in tokio ([#28](https://github.com/Vaiz/nfs3/pull/28))

## [0.1.0](https://github.com/Vaiz/nfs3/releases/tag/nfs3_client-v0.1.0) - 2025-02-22

### Changes

- Add nfs3_client crate ([#23](https://github.com/Vaiz/nfs3/pull/23))
