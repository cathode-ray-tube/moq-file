# MoQ File Recorder and Player

`moq-file` records a MoQ broadcast to a `.moq` file and replays that recording to a relay. Recordings include the Hang catalog and its audio and video rendition tracks. Replay publishes the catalog and selected tracks with their recorded timing.

## Requirements

- Rust and Cargo
- A reachable MoQ relay
- A broadcast available on the relay to record

`moq-file` can be built from the repository or installed from [`crates.io`](https://crates.io/crates/moq-file)

## Build

From the repository root:

```sh
cd rs
cargo build --release
```

Run the commands below from `rs`. You can use `cargo run --release --` or replace it with `target/release/moq-file`.

## Install from crates.io

The crate is published as `moq-file`, install the binary with:

```sh
cargo install moq-file
```

Cargo installs `moq-file` in its binary directory, usually `~/.cargo/bin`. Ensure that directory is on your `PATH`, then run it with:

```sh
moq-file --help
```

## Record

```sh
cargo run --release -- record <relay-url> <broadcast-name>
```

Choose an output file with `--output`:

```sh
cargo run --release -- record <relay-url> bbb.hang \
  --output recordings/bbb-hang.moq
```

Without `--output`, the file is created in the `recordings` directory with a filename derived from the broadcast name.

Press **Ctrl-C** to stop recording. Wait for the saved-recording message while the file is finalized.

## Replay

```sh
cargo run --release -- replay <relay-url> <file.moq>
```

By default, the replay broadcast name comes from the file’s name. Set it explicitly with `--broadcast-name`:

```sh
cargo run --release -- replay <relay-url> recordings/bbb-hang.moq \
  --broadcast-name bbb.replay
```

Replay publishes the catalog and recorded tracks to the relay, preserving frame timestamps and timing.

## Select tracks

Both commands accept repeatable `--include-track` and `--exclude-track` options. Track names must match the catalog exactly. If you specify include filters, only those tracks are selected; exclude filters then remove matching tracks.

```sh
cargo run --release -- replay <relay-url> recording.moq \
  --include-track video \
  --exclude-track video-low
```

The catalog is included regardless of track filters.

## Temporary files

During recording, temporary files are written to a hidden directory beside the output file. They are used to assemble the final `.moq` file when recording stops. If the process is interrupted before finalization, temporary files may remain and the recording may be incomplete.
