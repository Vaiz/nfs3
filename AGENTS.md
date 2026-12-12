# Agent Instructions

## Overview

This repository contains a Rust implementation of an NFS3 protocol with server and client components. The development environment is equipped with a comprehensive Rust MCP (Model Context Protocol) server that provides specialized tools for Rust development.

## Rust MCP Server Tools

The following Rust-specific tools are available through the MCP server and should be used for all Rust development tasks:

### Core Build & Test Tools

- **Generic arguments**:
  - Use `package: "crate-name"` to build a specific crate
  - Use `all_features: true` to build with all features enabled
  - Use `all_targets: true` to build all targets (e.g., tests, examples)
  - Use `warnings_as_errors: true` for strict checking

- **`Rust-cargo-build`**: Build the project using Cargo

- **`Rust-cargo-check`**: Fast compilation check without code generation
  - Preferred for quick validation during development
  - Use before making code changes to understand existing issues

- **`Rust-cargo-test`**: Run tests

- **`Rust-cargo-clippy`**: Advanced linting with Clippy
  - Use `fix: true` to automatically apply fixes for Clippy warnings
  - Use `allow_dirty: true` to allow dirty workspaces (useful for CI/CD)

- **`Rust-cargo-fmt`**: Code formatting with rustfmt
  - Use `all: true` to format all packages
  - Use `check: true` to verify formatting without applying changes

### Dependency Management

- **`Rust-cargo-add`**: Add dependencies to Cargo.toml
- **`Rust-cargo-remove`**: Remove dependencies from Cargo.toml
- **`Rust-cargo-update`**: Update dependencies in Cargo.lock
- **`cargo-unused-deps`**: Find unused and misplaced dependencies using nightly (no MCP wrapper available)
- **`Rust-cargo-deny-check`**: Security and compliance checking

### Development Workflow

- **`Rust-cargo-metadata`**: Get project metadata in JSON format
- **`Rust-cargo-search`**: Search for crates on crates.io
- **`Rust-cargo-info`**: Get information about specific crates

## Project Structure

```
nfs3/
├── crates/
│   ├── cargo_nfs3_server/     # Lightweight NFSv3 server tool
│   ├── nfs3_client/          # Async NFS3 client implementation
│   ├── nfs3_server/          # Async NFS3 server implementation
│   ├── nfs3_types/           # Types and utilities for NFS operations
│   ├── nfs3_macros/          # Procedural macros
│   └── nfs3_tests/           # Integration tests
├── .github/workflows/        # CI/CD workflows
└── scripts/                  # Build and utility scripts
```

## AI Agent Guidelines

### 1. Always Use Rust MCP Tools

- **DO**: Use `Rust-cargo-build` instead of `bash` commands like `cargo build`
- **DO**: Use `Rust-cargo-check` for quick validation
- **DO**: Use `Rust-cargo-clippy` for linting instead of manual clippy commands
- **WHY**: MCP tools provide better defaults, better structured output and better error handling

### 2. Development Workflow

When working on code changes:

1. **Check current state**: Use `Rust-cargo-check` with `all_targets: true, all_features: true`
2. **Make changes**: Edit code using appropriate tools
3. **Validate**: Use `Rust-cargo-clippy` with `workspace: true, all_targets: true`
4. **Format**: Use `Rust-cargo-fmt` with `all: true`
5. **Test**: Use `Rust-cargo-test` with `all_features: true`
6. **Build**: Use `Rust-cargo-build` with `all_targets: true, all_features: true` for final verification
7. **Check unused dependencies**: Load `.github/rust-toolchain.env` and run `cargo +"$RUSTFMT_TOOLCHAIN" unused-deps --workspace` to find unused and misplaced dependencies using the pinned nightly toolchain
8. **Check security compliance**: Use `Rust-cargo-deny-check` to verify security and compliance

### 3. Dependency Management

- When adding dependencies, prefer workspace-level dependencies in the root `Cargo.toml`

### 4. Code Quality Standards

This project follows strict code quality standards:

- **Clippy**: All clippy warnings must be addressed
- **Visibility**: Make an item `pub` only if another workspace crate uses it in non-test code; use `pub(crate)` otherwise.
  Tests never justify `pub`. Put tests that need private APIs in the crate's own `src/tests/`.
  Before updating a PR, sweep the `pub` items in its diff against the base branch.
- **Formatting**: Code must be formatted with rustfmt using nightly toolchain
- **Tests**: All changes must maintain test coverage
- **Documentation**: Public APIs must be documented
- **Code organization**: Keep each struct definition together with its `impl` blocks.
  Never interleave definitions or `impl` blocks belonging to different structs.
  Prefer placing different structs in separate modules.

### 5. API Design

- **Design for the workspace**: the crates are tightly coupled. Shape APIs around their real callers here, not hypothetical general-purpose ones.
- **Expose capabilities, not structure**: return a trait or plain type (`impl Buf`, `Bytes`) rather than internal layout (chunk lists, fields).
- **Simplicity over micro-optimisation**: don't add lazy initialisation, special cases or extra state to save a tiny allocation or copy. Do it only if a measurement shows the benefit.
- **Trace real control flow**: verify callers before introducing cancellation,
  retry, or reuse machinery. Distinguish cancelling an operation from cancelling
  its owning request; do not design for hypothetical reuse that callers never perform.
- **Resolve known decisions early**: prefer selecting behavior at initialization
  when the inputs already determine it. Avoid retaining inputs or adding state
  machines just to repeat that decision during each operation.
- **Respect error contracts**: if an error terminates an operation and invalidates
  its iterator or cursor, discard that state rather than caching it for reuse.
  Preserve existing optional-result semantics and failure diagnostics.
- **Keep sharing internal**: if a type is always shared, make it cheap-`Clone` (`Arc` field inside) and
  take `&self`. Don't return `Arc<Self>`, take `self: &Arc<Self>`, or wrap a type that already holds an `Arc`.
  Constructors return `Self`; background tasks capture an inner `Arc` of state, not `Weak<Self>`.
- **Name results**: return a struct with named fields, not `(T, bool)` tuples.
- **Return what callers use**: if the only caller converts the result (`.into()`, `Bytes::from`), return that type.
- **Map errors at the boundary**: internal modules use `io::Error`/own errors; convert to `nfsstat3` in `Fs` only.
- **Existing code is not a precedent**: check std at the MSRV before copying a local pattern or hand-rolling a loop.
- **Same side-effects on every path**: when cache/state invalidation follows an operation, apply it consistently
  on success and error paths across all sibling operations.

### 6. Documentation Placement and Audience

- Keep the root README focused on the project overview, crate responsibilities,
  and links to crate documentation.
- Use crate READMEs for purpose, getting started, common usage, and important
  behavior or limitations relevant to their audience.
- The CLI README is for users running the binary: document flags, operational
  limits, and observable behavior. Library READMEs are for developers integrating
  the crate: explain the overall usage and configuration model.
- Put method signatures, parameter semantics, return values, and implementer
  obligations in rustdoc on the relevant API, not in README paragraphs.
- Do not add a README paragraph merely because an API changed. Describe breaking
  changes and migration steps in the PR description or release notes.
- Keep each detail in its primary documentation location. Link to it rather than
  duplicating it unless another audience needs the detail in context.
- Before publishing or updating a PR, review all added or edited prose in the
  full PR diff against its base, including doc comments and edits from earlier
  commits. Check both technical accuracy and whether each detail belongs in
  that document for its intended reader.

### 7. Common Patterns

- After completing and validating requested changes, commit and push the current
  session branch unless the user explicitly asks otherwise. Keep the linked PR
  description accurate; do not leave completed work only in the local worktree.

#### Checking Project Health
```
1. Rust-cargo-check (all_features: true, all_targets: true)
2. Rust-cargo-clippy (warnings_as_errors: true)
3. Rust-cargo-test (all_features: true)
4. Rust-cargo-fmt (check: true)
```

#### Fixing Clippy Issues
```
1. Rust-cargo-clippy (all_targets: true, fix: true, allow_dirty: true)
2. Rust-cargo-fmt (all: true)
3. Rust-cargo-test (all_features: true)
```

#### Adding New Dependencies
```
1. Rust-cargo-add (package: "dependency-name", workspace: true if workspace dep)
2. Rust-cargo-deny-check (verify security compliance)
```

## Repository-Specific Context

### NFS3 Protocol Implementation

This project implements the NFS3 protocol in Rust with the following key components:

- **Types**: Core NFS3 types and RPC definitions
- **Server**: Async server implementation with pluggable VFS backends
- **Client**: Async client for NFS3 operations
- **Testing**: Comprehensive integration tests including WASM targets

### Key Files to Understand

- `crates/nfs3_types/src/lib.rs`: Core NFS3 type definitions
- `crates/nfs3_server/src/vfs/mod.rs`: Virtual file system traits
- `crates/nfs3_client/src/lib.rs`: Client API
- `crates/nfs3_tests/src/`: Integration test suites
