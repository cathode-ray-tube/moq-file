# moq-file (JavaScript)

A Node.js command-line implementation of [`moq-file`](https://github.com/cathode-ray-tube/moq-file) for recording and replaying MoQ broadcasts. It uses `@moq/net` to connect to a relay and stores recordings in the `.moq` container format used by the Rust implementation.

> **Status:** Experimental. The TypeScript port is under development and has not yet been validated against every relay or stream. The JavaScript implementation is a Node.js CLI, not a browser implementation.

## Requirements

- Node.js 20 or later
- npm
- Access to a MoQ relay
- A MoQ broadcast with a `catalog.json` track

## Install

From the repository root, install the monorepo dependencies:

```bash
npm install
```

The JavaScript workspace declares `@moq/net` and the TypeScript development tools. npm installs the version tagged `latest` and records the resolved versions in the root `package-lock.json`.

## Build and check

Run these commands from the repository root:

```bash
npm run check
npm run build
```

Or from the `js` directory:

```bash
npm run check
npm run build
```

## Record a broadcast

From the repository root:

```bash
npm run record -- <relay-url> <broadcast-name>
```

For example:

```bash
npm run record -- https://cdn.moq.dev/anon my-broadcast
```

By default, the recording is saved under `recordings/`. The output filename is based on the broadcast name. Press **Ctrl-C** to stop recording and save the file.

To choose an output path:

```bash
npm run record -- https://cdn.moq.dev/anon my-broadcast --output recordings/session.moq
```

To record only selected tracks, repeat `--include-track`:

```bash
npm run record -- https://cdn.moq.dev/anon my-broadcast \
  --include-track video \
  --include-track audio
```

To exclude tracks, repeat `--exclude-track`:

```bash
npm run record -- https://cdn.moq.dev/anon my-broadcast \
  --exclude-track chat
```

Include and exclude filters match track names exactly. When include filters are present, only included tracks are recorded, except any tracks explicitly excluded.

## Replay a recording

From the repository root:

```bash
npm run replay -- <relay-url> <recording-file>
```

For example:

```bash
npm run replay -- https://cdn.moq.dev/anon recordings/session.moq
```

By default, the replay broadcast name is derived from the recording filename. Set it explicitly with `--broadcast-name`:

```bash
npm run replay -- https://cdn.moq.dev/anon recordings/session.moq \
  --broadcast-name my-replay
```

Replay can also filter tracks:

```bash
npm run replay -- https://cdn.moq.dev/anon recordings/session.moq \
  --include-track video \
  --exclude-track audio
```

## Run the CLI directly

From the `js` directory, you can bypass the root workspace scripts:

```bash
npm run moq-file -- record https://cdn.moq.dev/anon my-broadcast
npm run moq-file -- replay https://cdn.moq.dev/anon recordings/my-broadcast.moq
```

## Recording format and catalog

The JavaScript implementation writes version 2 `.moq` containers. The container stores the catalog frame and indexed frame data for each recorded track. It expects a `catalog.json` track whose first frame contains JSON; it uses the catalog’s audio, video, and JSON track entries to discover data tracks.

## Current limitations

- This is an experimental Node.js implementation; behavior may differ from the Rust version.
- The catalog is treated as a JSON payload and preserved for replay. Other catalog formats or track names are not handled.
- Track filters use exact names; glob patterns are not supported.
- JavaScript timestamps are represented as safe integers, so recordings with timestamps outside JavaScript’s safe integer range are unsupported.
- Relay-specific behavior and package API changes may require updates as `@moq/net` evolves.
