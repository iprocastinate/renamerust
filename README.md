# AutoRename-RS (MTProto Rust Migration Scaffold)

This directory contains the revised, MTProto-preserving Rust migration architecture and deployment scaffold for AutoRename, alongside the intact, verified Python reference implementation in `../`.

## Current Verification Boundary

- **Verified Python Reference (`../`)**: Reached **33 / 33 passing tests** via `python -m pytest AutoRename-main/tests -v` plus local micro-benchmarks (`79.84 MB` RSS after core import, `175.11 MB/s` loopback HTTP transfer, `176.28 MB/s` sparse disk write).
- **Uncompiled Rust Scaffold (`autorename-rs/`)**: `rustc`, `cargo`, C linkers (`cl`/`gcc`), and `crates.io` network access are not installed in the current sandbox. No Rust binaries or prototypes have been compiled or executed yet.

See [`ARCHITECTURE.md`](ARCHITECTURE.md), [`Cargo.toml`](Cargo.toml), [`Dockerfile`](Dockerfile), and [`koyeb.yaml`](koyeb.yaml) for the full design, crate compatibility matrix, raw MTProto RPC mapping, build instructions, and Koyeb service specification.
