# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.0](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.5.1...nfs3_macros-v0.6.0) - 2026-12-06

### Added

- [**breaking**] `XdrCodec` now generates implementations for the bytes-based `Encoder` and `Decoder` in `nfs3_types` 0.6.0. The derive name is unchanged, but generated `Pack::pack` and `Unpack::unpack` signatures are incompatible with the previous codec ([#187](https://github.com/Vaiz/nfs3/pull/187)).

### Changed

- [**breaking**] Raise the minimum supported Rust version to 1.95 ([#171](https://github.com/Vaiz/nfs3/pull/171)).
- Release alongside `nfs3_types` 0.6.0, which pins this macro crate to exactly `=0.6.0`.

## [0.5.1](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.5.0...nfs3_macros-v0.5.1) - 2026-10-21

### Other

- update Cargo.toml dependencies

## [0.5.0](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.4.0...nfs3_macros-v0.5.0) - 2026-02-14

### Other

- [**breaking**] bump msrv to 1.88 ([#132](https://github.com/Vaiz/nfs3/pull/132))

## [0.4.0](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.3.4...nfs3_macros-v0.4.0) - 2025-06-29

### Changes

- [**breaking**] drop xdr-codec dependency ([#98](https://github.com/Vaiz/nfs3/pull/98))

## [0.3.4](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.3.3...nfs3_macros-v0.3.4) - 2025-06-15

### Changes

- set MSRV to 1.85 ([#85](https://github.com/Vaiz/nfs3/pull/85))

## [0.3.3](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.3.2...nfs3_macros-v0.3.3) - 2025-04-27

### Changes

- update dependencies

## [0.3.2](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.3.1...nfs3_macros-v0.3.2) - 2025-04-13

### Changes

- apply new clippy rules ([#66](https://github.com/Vaiz/nfs3/pull/66))

## [0.3.1](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.3.0...nfs3_macros-v0.3.1) - 2025-03-23

### Changes

- update dependencies

## [0.3.0](https://github.com/Vaiz/nfs3/compare/nfs3_macros-v0.2.0...nfs3_macros-v0.3.0) - 2025-03-02

### Changes

- [**breaking**] update to Rust 2024 ([#32](https://github.com/Vaiz/nfs3/pull/32))
