# MoQ File Recorder

This Rust program subscribes to a MoQ broadcast, records its Hang catalog and video rendition tracks, and writes them into a `.moq` container file.

> Status:  Recording functional, playback to be added

**For the latest functional features, choose the `full-test` implementation in this folder**

## Requirements

- Rust and Cargo installed.
- A reachable MoQ relay and a broadcast available through it.

## Build

From the repository root:

```bash
cd rs
cargo build --release
```

The release executable is `target/release/moq-file` (relative to the Rust project directory).

## Run

```bash
cargo run --release -- record <relay-url> <broadcast-name> [--output <file.moq>]
```

For example:

```bash
cargo run --release -- record <relay-url> bbb.hang
```

Replace `<relay-url>` with the URL of a relay serving the broadcast.

To set the output path:

```bash
cargo run --release -- record <relay-url> bbb.hang \
  --output recordings/bbb-hang.moq
```

If `--output` is omitted, the recorder creates a file named from the broadcast name in the current directory. The name is hex-encoded for safe use as a filename; for example, `bbb.hang` becomes `6262622e68616e67.moq`.

## Stop recording

Press **Ctrl-C** in the terminal running the recorder. It signals the recorder tasks to stop, flushes their temporary files, and assembles the final `.moq` container. Wait for the finalization messages before closing the terminal.

## What gets recorded

The recorder resolves the broadcast, subscribes to its Hang catalog, and records the catalog track plus each video rendition listed in the catalog. Each rendition is saved as a separate track section in the final container. Multiple renditions can increase the output size.

The recorder buffers one group at a time before writing it. If a group is superseded and returns `Old`, that group is discarded and recording continues with the next group. This avoids writing a partial group, but uses memory for the group currently being read.

## Output files

While recording, temporary catalog, frame, and index files are stored in a hidden directory beside the output file. For the default output for `bbb.hang`, this directory is:

```text
.6262622e68616e67.recording/
```

The final `.moq` file is assembled from these temporary sections when recording stops. If the process is interrupted before finalization, temporary files may remain and the final container may be missing or incomplete.

## Check the output size

Linux:

```bash
ls -lh 6262622e68616e67.moq
stat -c '%s bytes' 6262622e68616e67.moq
```

macOS:

```bash
ls -lh 6262622e68616e67.moq
stat -f '%z bytes' 6262622e68616e67.moq
```

## Troubleshooting

### The broadcast cannot be found

Check that the relay URL and broadcast name are correct, the relay is reachable, and the broadcast is being announced and served.

### Recording stops with an `old` error

`Old` means a group was superseded while it was being read. The recorder should discard that group and continue. If it exits instead, make sure you are building the version of the code that handles `Old` as a recoverable group error.

### Build errors

Run Cargo from the `rs` directory and check that Rust and Cargo are installed:

```bash
rustc --version
cargo --version
```

If dependencies cannot be downloaded, check your network connection and retry the build.
