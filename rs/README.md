# moq-file

`moq-file` records a MoQ broadcast to a `.moq` file and replays that recording to a relay. Recordings include the Hang catalog and its audio and video rendition tracks. Replay publishes the catalog and selected tracks with their recorded timing.

Recordings include section hashes. You can also sign a recording when you create it. Replay verifies hashes and any signature by default.

## What you need

- Rust and Cargo
- A reachable MoQ relay
- A broadcast available on that relay
- The broadcast name, exactly as the relay expects it

## Install

### Build from the repository

From the repository root, run:

```sh
cd rs
cargo build --release
```

Run the commands in this README from the `rs` directory. The examples use `cargo run --release --`. You can also run the compiled binary directly:

```sh
target/release/moq-file --help
```

### Install from crates.io

Install the `moq-file` binary with Cargo:

```sh
cargo install moq-file
```

Cargo usually installs it in `~/.cargo/bin`. If the `moq-file` command isn’t found, make sure that directory is on your `PATH`. Check that the installation worked:

```sh
moq-file --help
```

## Record a broadcast

The basic command is:

```sh
cargo run --release -- record <relay-url> <broadcast-name>
```

Replace `<relay-url>` with your relay’s address and `<broadcast-name>` with the name of the broadcast. For example:

```sh
cargo run --release -- record https://relay.example.com bbb.hang
```

To choose where the recording is saved, use `--output`:

```sh
cargo run --release -- record https://relay.example.com bbb.hang \
  --output recordings/bbb-hang.moq
```

Without `--output`, the file is created in the `recordings` directory with a filename based on the broadcast name.

Press **Ctrl-C** to stop recording. Wait for the saved-recording message before closing the terminal so the file can be finalized.

### Sign a recording

To sign a recording, specify a signing algorithm:

```sh
cargo run --release -- record https://relay.example.com bbb.hang \
  --output recordings/bbb-hang.moq \
  --signing-algorithm ed25519
```

Supported algorithms are `ed25519`, `mldsa44`, `mldsa65`, and `mldsa87`.

You can optionally provide a seed as a 64-character hexadecimal value or as a path to a labeled seed file:

```sh
cargo run --release -- record https://relay.example.com bbb.hang \
  --output recordings/bbb-hang.moq \
  --signing-algorithm ed25519 \
  --signing-seed <seed-or-file>
```

Replace `<seed-or-file>` with the seed value or file path. `--signing-seed` requires `--signing-algorithm`.

## Replay a recording

The basic command is:

```sh
cargo run --release -- replay <relay-url> <file.moq>
```

For example:

```sh
cargo run --release -- replay https://relay.example.com recordings/bbb-hang.moq
```

By default, the replay broadcast name is based on the input file’s name. Set a different name with `--broadcast-name`:

```sh
cargo run --release -- replay https://relay.example.com recordings/bbb-hang.moq \
  --broadcast-name bbb.replay
```

Replay publishes the catalog and selected tracks to the relay, preserving the recording’s frame timestamps and timing.

## Verify a recording

Replay verifies section hashes and any signature by default. To provide a trusted public key, pass it as hexadecimal bytes:

```sh
cargo run --release -- replay https://relay.example.com recordings/bbb-hang.moq \
  --public-key <hex-public-key>
```

Replace `<hex-public-key>` with the public key’s hexadecimal bytes.

To turn verification off, use:

```sh
cargo run --release -- replay https://relay.example.com recordings/bbb-hang.moq \
  --verify false
```

`--public-key` requires verification to be enabled. Don’t use it with `--verify false`.

## Select tracks

Both `record` and `replay` accept repeatable `--include-track` and `--exclude-track` options. Track names must match the catalog exactly.

- If you use `--include-track`, only the listed tracks are selected.
- `--exclude-track` removes matching tracks from the selection.

For example, replay the `video` track but leave out `video-low`:

```sh
cargo run --release -- replay https://relay.example.com recordings/bbb-hang.moq \
  --include-track video \
  --exclude-track video-low
```

You can repeat either option to specify multiple tracks:

```sh
cargo run --release -- record https://relay.example.com bbb.hang \
  --include-track audio \
  --include-track video \
  --exclude-track video-low
```

## Get help

Show all available commands and options:

```sh
cargo run --release -- --help
```

Show options for a specific command:

```sh
cargo run --release -- record --help
cargo run --release -- replay --help
```
