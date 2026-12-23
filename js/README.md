# @cathode-ray-tube/moq-file

JavaScript and TypeScript APIs for recording and replaying MoQ broadcasts using the `MOQFILE` container format, version 3. Recordings include integrity hashes and a Merkle root; browser and Node.js recordings can also be signed.

## Installation

```sh
npm install @cathode-ray-tube/moq-file
```

Node.js 26 or later is required for the Node.js entry point. Browser features require the browser APIs they use. Browser recording requires Origin Private File System (OPFS) support for temporary recording sections. `recordToFile()` also requires a `FileSystemFileHandle`, typically obtained through a user-initiated file picker.

## Entry points

The package root is the browser API and is equivalent to `@cathode-ray-tube/moq-file/browser`:

```ts
import {
  recordToFile,
  recordToBlob,
  replayBlob,
} from "@cathode-ray-tube/moq-file";
```

For Node.js, use the Node-specific entry point:

```ts
import { record, replay } from "@cathode-ray-tube/moq-file/node";
```

Core container utilities are available from `@cathode-ray-tube/moq-file/core`.

## Browser recording

`recordToFile()` records section data to temporary OPFS files as it arrives, then streams the completed container to the selected file. It avoids retaining the entire recording in JavaScript memory.

Obtain the destination handle in response to a user action. Abort the supplied signal to stop recording and finalize the file:

```ts
import { recordToFile } from "@cathode-ray-tube/moq-file/browser";

const fileHandle = await window.showSaveFilePicker({
  suggestedName: "recording.moq",
});

const controller = new AbortController();

const recording = recordToFile({
  relayUrl: "https://relay.example",
  broadcastName: "example-broadcast",
  fileHandle,
  signal: controller.signal,
});

// Stop when appropriate in your application:
controller.abort();
await recording;
```

Use `include` and `exclude` to filter tracks:

```ts
await recordToFile({
  relayUrl: "https://relay.example",
  broadcastName: "example-broadcast",
  fileHandle,
  signal: controller.signal,
  include: ["video"],
  exclude: ["video/low"],
});
```

Browser recording options:

- `relayUrl` and `broadcastName`: relay and broadcast to record.
- `fileHandle`: destination handle for `recordToFile()`.
- `include` and `exclude`: optional track-name filters.
- `signal`: required `AbortSignal`; abort it to stop and finalize the recording.
- `algorithm`, `seed`, and `seedFileHandle`: optional signing settings. See [Signing and verification](#signing-and-verification).

### In-memory browser recording

`recordToBlob()` has the same recording options except it does not take a `fileHandle`. It returns the completed recording as a `Blob`. Temporary OPFS files are still used while recording, so it is useful for short recordings or when the caller needs a `Blob`:

```ts
import { recordToBlob } from "@cathode-ray-tube/moq-file/browser";

const controller = new AbortController();

const recording = recordToBlob({
  relayUrl: "https://relay.example",
  broadcastName: "example-broadcast",
  signal: controller.signal,
});

// Stop when appropriate in your application:
controller.abort();
const blob = await recording;
```

## Browser replay

`replayBlob()` replays a `Blob` to a relay. The blob can come from `recordToBlob()`, a browser file picker, or another source:

```ts
import { replayBlob } from "@cathode-ray-tube/moq-file/browser";

await replayBlob({
  relayUrl: "https://relay.example",
  file: blob,
  broadcastName: "replayed-broadcast",
});
```

Browser replay options are `relayUrl`, `file` (a `Blob`), `broadcastName`, optional `include` and `exclude` track filters, and the verification options described in [Signing and verification](#signing-and-verification).

## Node.js recording and replay

The Node.js API records to and replays from file paths. Recording requires an `AbortSignal`; abort it to stop recording and write the completed container:

```ts
import { record, replay } from "@cathode-ray-tube/moq-file/node";

const controller = new AbortController();

const recording = record({
  relayUrl: "https://relay.example",
  broadcastName: "example-broadcast",
  output: "./recording.moq",
  signal: controller.signal,
});

// Stop when appropriate in your application:
controller.abort();
await recording;

await replay({
  relayUrl: "https://relay.example",
  file: "./recording.moq",
});
```

For a long-running process, connect the abort controller to your application's shutdown handling.

Node.js `RecordOptions` support `relayUrl`, `broadcastName`, `output`, optional `include` and `exclude` track filters, and `signal`. To sign a recording, also provide `algorithm` and `seed`; see [Signing and verification](#signing-and-verification).

Node.js `ReplayOptions` support `relayUrl`, `file`, optional `broadcastName`, `include` and `exclude` track filters, and the verification options below. If `broadcastName` is omitted, replay derives the name from the file name.

## Signing and verification

The supported signature algorithms are:

- `ed25519`
- `mldsa44`
- `mldsa65`
- `mldsa87`

### Browser recording signatures

Browser recording can sign a container by setting `algorithm` and providing either `seed` or `seedFileHandle`:

```ts
await recordToFile({
  relayUrl: "https://relay.example",
  broadcastName: "example-broadcast",
  fileHandle,
  signal: controller.signal,
  algorithm: "ed25519",
  seed: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
});
```

The seed is exactly 32 bytes, represented by 64 hexadecimal characters. `seed` may contain just the hexadecimal seed, or a labeled seed file's contents: the algorithm name on the first line and the seed on the next line. The label must match `algorithm`.

Use `seedFileHandle` to read an existing seed file or to persist a newly generated seed. If the selected file is empty, recording generates a cryptographically random 32-byte seed and writes the algorithm label and seed to that file. Supply either `seed` or `seedFileHandle`, not both. A signing algorithm is required when supplying a seed; if an algorithm is selected, a seed or seed file handle is required.

### Node.js recording signatures

Node.js recording can sign a container by setting `algorithm` and providing `seed`:

```ts
await record({
  relayUrl: "https://relay.example",
  broadcastName: "example-broadcast",
  output: "./recording.moq",
  signal: controller.signal,
  algorithm: "ed25519",
  seed: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
});
```

The seed is exactly 32 bytes, represented by 64 hexadecimal characters. It may contain just the hexadecimal seed, or a labeled seed file's contents: the algorithm name on the first line and the seed on the next line. The label must match `algorithm`. Node.js recording does not generate or persist a seed; provide one using the `seed` option. A signing algorithm is required when supplying a seed, and a seed is required when selecting an algorithm.

Keep signing seeds secure. Anyone with a seed can create signatures using its corresponding key.

### Verification during replay

Replay verifies container integrity by default. Verification checks the section hashes and Merkle root, and verifies a signature when the container contains one. Set `verify: false` to disable verification:

```ts
await replay({
  relayUrl: "https://relay.example",
  file: "./recording.moq",
  verify: false,
});
```

To require a particular signer, provide its algorithm and public key. The key may be lowercase hexadecimal text or a `Uint8Array`:

```ts
await replay({
  relayUrl: "https://relay.example",
  file: "./recording.moq",
  verify: true,
  publicKey: {
    algorithm: "ed25519",
    key: "public-key-hex",
  },
});
```

Use the same `verify` and `publicKey` options with browser `replayBlob()`. When a public key is supplied, replay requires a signed container and checks that the manifest's algorithm and public key match the supplied values before accepting its signature. A signature proves the file was signed by the holder of the corresponding private key; compare the public key against a trusted value to establish who that signer is.

## Container utilities

The core entry point exports container encoders, decoders, and reader helpers:

```ts
import {
  readContainer,
  loadEntries,
  readFramePayload,
} from "@cathode-ray-tube/moq-file/core";
```

Containers use version 3 metadata and an integrity manifest. Sections are hashed, combined into a Merkle root, and optionally signed.

## Build and checks

From this package directory:

```sh
npm run build
npm run check
npm test
```

The build creates separate `core`, `node`, and `browser` outputs in `dist/`. `npm run check` type-checks all three targets. Tests run with Node's test runner through `tsx`.

## License

This project is dual-licensed: MIT OR Apache-2.0, at your choice. See `LICENSE-MIT` and `LICENSE-APACHE-2.0` in the repository root.
