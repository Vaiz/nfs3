# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.0](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.5.3...nfs3_types-v0.6.0) - 2026-12-06

### Added

- Bytes-based `Encoder`, `Decoder`, and `Encoded` buffers, with shared READ/WRITE payloads and vectored output ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- `RecordBuf` for reassembling incoming RPC fragments ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- `BoundedOpaque` and `BoundedVec` with checked construction and decoding ([#191](https://github.com/Vaiz/nfs3/pull/191), [#197](https://github.com/Vaiz/nfs3/pull/197)).
- Additional standard trait implementations without unnecessary generic bounds ([#188](https://github.com/Vaiz/nfs3/pull/188)).

### Changed

- [**breaking**] `Pack::pack` takes `&mut Encoder` and returns `Result<()>`; `Unpack::unpack` takes `&mut Decoder` and returns `Result<Self>`. Use `packed_size`, `Encoder::len`, or `Decoder::remaining` instead of the former returned byte counts ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- [**breaking**] `Opaque` no longer exposes a `Cow` field or the `new`/`from_vec` constructors. Use `borrowed`, `owned`, or `from_bytes`, and `into_bytes` for ownership transfer ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- [**breaking**] RPC authentication bodies, AUTH_UNIX machine names/groups, NFS handles, and MOUNT handles/paths/names use bounded fields. `opaque_auth::auth_unix` now returns a `Result`; use checked constructors or `TryFrom` when building bounded values ([#191](https://github.com/Vaiz/nfs3/pull/191)).
- [**breaking**] MOUNT authentication flavors use `BoundedVec<u32, 12>`. This is an implementation limit, not an RFC bound ([#197](https://github.com/Vaiz/nfs3/pull/197)).
- [**breaking**] `fragment_header::new` takes a `usize` and returns a `Result`, rejecting lengths that cannot fit the RPC marker ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- [**breaking**] Replace `xdr_codec::Error::Io` with codec-specific errors, including `UnexpectedEof`, `NonZeroPadding`, and `TrailingBytes` ([#187](https://github.com/Vaiz/nfs3/pull/187)).
- [**breaking**] Raise the minimum supported Rust version to 1.95 ([#171](https://github.com/Vaiz/nfs3/pull/171)).
- Pin `nfs3_macros` to exactly `=0.6.0`, matching this crate's version and codec interface.
- Store short opaque payloads inline and reuse XDR padding ([#196](https://github.com/Vaiz/nfs3/pull/196), [#202](https://github.com/Vaiz/nfs3/pull/202)).

### Fixed

- Reject RPC records with more than 256 fragments, including empty and final fragments ([#211](https://github.com/Vaiz/nfs3/pull/211)).
- Validate XDR lengths before allocating payloads and reject nonzero padding ([#187](https://github.com/Vaiz/nfs3/pull/187)).

## [0.5.3](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.5.2...nfs3_types-v0.5.3) - 2026-10-21

### Other

- updated the following local packages: nfs3_macros

## [0.5.2](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.5.1...nfs3_types-v0.5.2) - 2026-05-24

### Added

- implement `Display` for `auth_stat`

## [0.5.1](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.5.0...nfs3_types-v0.5.1) - 2026-04-13

### Added

- implement `Display` for `stable_how` ([#147](https://github.com/Vaiz/nfs3/pull/147))

## [0.5.0](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.4.2...nfs3_types-v0.5.0) - 2026-02-14

### Other

- [**breaking**] bump msrv to 1.88 ([#132](https://github.com/Vaiz/nfs3/pull/132))

## [0.4.2](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.4.1...nfs3_types-v0.4.2) - 2025-12-24

### Added

- additional trait implementations for nfs3_types ([#121](https://github.com/Vaiz/nfs3/pull/121))

## [0.4.1](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.4.0...nfs3_types-v0.5.0) - 2025-07-26

### Changes

- implement additional traits for nfs types ([#106](https://github.com/Vaiz/nfs3/pull/106))

## [0.4.0](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.3.4...nfs3_types-v0.4.0) - 2025-06-29

### Changes

- [**breaking**] drop xdr-codec dependency ([#98](https://github.com/Vaiz/nfs3/pull/98))
- add expect and eq methods for Nfs3Result ([#101](https://github.com/Vaiz/nfs3/pull/101))

## [0.3.4](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.3.3...nfs3_types-v0.3.4) - 2025-06-15

### Changes

- derive `Default` for `createverf3` ([#90](https://github.com/Vaiz/nfs3/pull/90))
- set MSRV to 1.85 ([#85](https://github.com/Vaiz/nfs3/pull/85))

## [0.3.3](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.3.2...nfs3_types-v0.3.3) - 2025-04-27

### Changes

- update dependencies

## [0.3.2](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.3.1...nfs3_types-v0.3.2) - 2025-04-13

### Changes

- apply new clippy rules ([#66](https://github.com/Vaiz/nfs3/pull/66))
- add `fragment_header` type ([#61](https://github.com/Vaiz/nfs3/pull/61))
- add `Display` trait for some enums
- add `PackedSize` implementation for mountres3 
- fix `PackedSize` implementation for `Nfs3Result`
- add `nfspath3::into_owned` method

## [0.3.1](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.3.0...nfs3_types-v0.3.1) - 2025-03-23

### Changes

- add `opaque_auth::clone`, `opaque_auth::auth_unix`, `opaque_auth::borrow` methods
- add `List::is_empty` method


## [0.3.0](https://github.com/Vaiz/nfs3/compare/nfs3_types-v0.2.0...nfs3_types-v0.3.0) - 2025-03-02

### Changes

- fix ACCESS3res type ([#36](https://github.com/Vaiz/nfs3/pull/36))
- [**breaking**] update to Rust 2024 ([#32](https://github.com/Vaiz/nfs3/pull/32))

## [0.1.0](https://github.com/Vaiz/nfs3/releases/tag/nfs3_types-v0.1.0) - 2025-02-09

### Changes

- split into smaller crates, rewrite XDR encoding ([#5](https://github.com/Vaiz/nfs3/pull/5))
