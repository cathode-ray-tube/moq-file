![moq-file-diagram](https://github.com/cathode-ray-tube/moq-file/blob/main/assets/moq-file-diagram.jpeg)

[![JavaScript Tests](https://github.com/cathode-ray-tube/moq-file/actions/workflows/test-js.yml/badge.svg)](https://github.com/cathode-ray-tube/moq-file/actions/workflows/test-js.yml)
[![Rust Tests](https://github.com/cathode-ray-tube/moq-file/actions/workflows/test-rust.yml/badge.svg)](https://github.com/cathode-ray-tube/moq-file/actions/workflows/test-rust.yml)
[![CodeQL](https://github.com/cathode-ray-tube/moq-file/actions/workflows/github-code-scanning/codeql/badge.svg)](https://github.com/cathode-ray-tube/moq-file/actions/workflows/github-code-scanning/codeql)
![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)
[![crates.io version](https://img.shields.io/crates/v/moq-file.svg)](https://crates.io/crates/moq-file)
[![moq-file crates.io downloads](https://img.shields.io/crates/d/moq-file.svg)](https://crates.io/crates/moq-file)
[![npm](https://img.shields.io/npm/v/@cathode-ray-tube/moq-file)](https://www.npmjs.com/package/@cathode-ray-tube/moq-file)
[![moq-file npm downloads](https://img.shields.io/npm/dm/@cathode-ray-tube/moq-file)](https://www.npmjs.com/package/@cathode-ray-tube/moq-file)

# moq-file

**moq-file** is a file format for recording a Media over QUIC (MoQ) broadcast and replaying it later. A recording preserves the catalog and complete MoQ frames, enabling real-time replay, timestamp-based seeking, and offline processing. Files have the `.moq` extension.

> **Status:** Early-stage proposal. The format and implementation may change. Rust and JavaScript now available.

## Goals

- Preserve catalog messages, including catalog updates and deltas.
- Store complete MoQ frames and group boundaries so a recording can be replayed.
- Support per-track indexing and timestamp seeking.
- Allow recording components to be written incrementally, then assembled into one file.

## Getting started

`moq-file` is published on [crates.io](https://crates.io/crates/moq-file). Install the binary with:

```bash
cargo install moq-file
```

Cargo usually installs binaries in `~/.cargo/bin`. Make sure that directory is on your `PATH`, then check the installation:

```bash
moq-file --help
```

Alternatively, build it from the repository.

### 1. Clone the repository

```bash
git clone https://github.com/cathode-ray-tube/moq-file.git
cd moq-file/rs
```

### 2. Build

```bash
cargo build --release
```

Run the following commands from the `rs` directory. The examples use `cargo run --release --`. You can also run the compiled binary directly with `target/release/moq-file`.

### 3. Record a broadcast

```bash
cargo run --release -- record <relay-url> <broadcast-name>
```

Replace `<relay-url>` with the address of your MoQ relay and `<broadcast-name>` with the name of the broadcast you want to record. The relay must be reachable, and the broadcast must be available on it.

By default, the recording is saved under `recordings/` with a filename derived from the broadcast name. To choose a different output file:

```bash
cargo run --release -- record <relay-url> <broadcast-name> \
  --output recordings/output.moq
```

To record only selected tracks, use `--include-track` and `--exclude-track`. Track names must match the catalog exactly. You can repeat either option:

```bash
cargo run --release -- record <relay-url> <broadcast-name> \
  --include-track audio \
  --include-track video \
  --exclude-track video-low
```

To sign the recording, specify a signing algorithm. Supported algorithms are `ed25519`, `mldsa44`, `mldsa65`, and `mldsa87`:

```bash
cargo run --release -- record <relay-url> <broadcast-name> \
  --output recordings/output.moq \
  --signing-algorithm ed25519
```

You can optionally provide a seed as a 64-character hexadecimal value or as a path to a labeled seed file:

```bash
cargo run --release -- record <relay-url> <broadcast-name> \
  --output recordings/output.moq \
  --signing-algorithm ed25519 \
  --signing-seed <seed-or-file>
```

`--signing-seed` requires `--signing-algorithm`.

Press **Ctrl-C** to stop recording. Wait for the saved-recording message while the file is finalized.

### 4. Replay a recording

```bash
cargo run --release -- replay <relay-url> recordings/output.moq
```

Replay verifies section hashes and any signature by default, then publishes the catalog and recorded tracks to the relay while preserving their recorded timing.

By default, the replay broadcast name is derived from the file’s name. Set it explicitly with `--broadcast-name` if needed:

```bash
cargo run --release -- replay <relay-url> recordings/output.moq \
  --broadcast-name output.replay
```

To provide a trusted public key as hexadecimal bytes:

```bash
cargo run --release -- replay <relay-url> recordings/output.moq \
  --public-key <hex-public-key>
```

Verification is enabled by default. To disable it, use:

```bash
cargo run --release -- replay <relay-url> recordings/output.moq \
  --verify false
```

`--public-key` requires verification to be enabled, so it cannot be used with `--verify false`.

To replay only selected tracks, use the same repeatable track filters:

```bash
cargo run --release -- replay <relay-url> recordings/output.moq \
  --include-track video \
  --exclude-track video-low
```

For additional options and details, see [`rs/README.md`](https://github.com/cathode-ray-tube/moq-file/blob/main/rs/README.md).

## File layout

A finalized `{broadcast_name}.moq` file contains a header, metadata, and the data sections referenced by that metadata:

```text
+----------------------------------+
| Magic: ASCII "MOQFILE"           |
+----------------------------------+
| Container version                |
+----------------------------------+
| Metadata length                  |
+----------------------------------+
| Metadata                         |
|  - Catalog format identifier     |
|  - Catalog message data          |
|  - Track identities              |
|  - Per-track section descriptors |
|    (offsets and lengths)         |
+----------------------------------+
| Per-track index and frame        |
| sections                         |
+----------------------------------+
| Integrity section                |
|  - Per-section SHA-256 hashes    |
|  - Merkle root                   |
|  - Optional Ed25519 or ML-DSA    |
|    signature                     |
+----------------------------------+
```

The metadata identifies the catalog format and preserves catalog messages in their original order, including updates or deltas. Catalog data is treated as opaque by the container; catalog-specific parsing is left to the reader.

Each track has its own index and frames section. Section descriptors in the metadata let a reader locate them.

Section offsets in the metadata are relative to the start of the data area: the byte immediately after the metadata. This lets the finalizer assemble the data sections without accounting for the header or metadata size when calculating their offsets.

## Index and frames

An index entry maps a timestamp to an frame in that track’s frames section:

```text
timestamp | frame offset | frame length | group boundary flag
```
The timestamp comes first. The frame offset is relative to the beginning of that track’s frames section. The frame length allows the reader to retrieve the complete frame.

The frames section stores complete MoQ frames, not just media payloads. The timestamp’s units and meaning, the index entry’s binary encoding, and the on-disk encoding of complete MoQ frames must be defined by the container version.

## Recording and finalization

While recording, the recorder appends catalog messages, index entries, and complete MoQ frames to separate temporary files:

```text
{broadcast_name}.catalog.moq
{track_name}.{broadcast_name}.index.moq
{track_name}.{broadcast_name}.frames.moq
```
When the broadcast ends, the finalizer assembles the catalog, each track’s index and frames, and the metadata into:

```text
{broadcast_name}.moq
```
The metadata is written with the final section offsets and lengths. Track names used in temporary filenames must be escaped, encoded or hashed so they cannot accidentally create directories or invalid paths.

## File Integrity

The file is divided into sections, each hashed with `SHA-256`. These hashes form a Merkle tree whose root is stored in the file’s integrity metadata. Verification recomputes the root to detect corruption and identify altered sections. An optional `Ed25519` or `ML-DSA` signature can authenticate the root; without it, the hashes detect changes but do not prove who made them.

## License

This project is dual-licensed: MIT OR Apache-2.0, choose either. See `LICENSE-MIT` and `LICENSE-APACHE-2.0` in the repository root.

![moq-file-logo](https://github.com/cathode-ray-tube/moq-file/blob/main/assets/moq-file.jpeg)
