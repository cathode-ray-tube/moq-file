# @cathode-ray-tube/moq-file

JavaScript and TypeScript APIs for recording and replaying MoQ broadcasts using
the `MOQFILE` container format.

## Entry points

The package root (`@cathode-ray-tube/moq-file`) is the browser API. It is equivalent to
`@cathode-ray-tube/moq-file/browser`.

```ts
import { recordToFile, replayBlob } from "@cathode-ray-tube/moq-file";
```
For `Node.js`, use the Node-specific entry point:

```ts
import { record, replay } from "@cathode-ray-tube/moq-file/node";
```

## Requirements

- Node.js 26 or later for the Node entry point.
- A browser with the APIs required by the selected browser feature.
- The browser recording functions require Origin Private File System (OPFS)
  support for temporary recording sections.
- `recordToFile()` also requires a `FileSystemFileHandle`, typically obtained
  from a user-initiated file picker.

## Install

```sh
npm install @cathode-ray-tube/moq-file
```

## Build and checks

From this directory:

```sh
npm run build
npm run check
npm test
```

The build creates separate `core`, `node`, and `browser` outputs in `dist/`.
`npm run check` type-checks all three targets. Tests run with Node’s test runner
through `tsx`.

## Browser recording

`recordToFile()` records section data into temporary OPFS files as it arrives,
then assembles the final container by streaming those files to the chosen
destination. This avoids retaining the full recording in JavaScript memory.

The destination handle should be obtained in response to a user action:

```ts
import { recordToFile } from "@cathode-ray-tube/moq-file/browser";

const fileHandle = await window.showSaveFilePicker({
	suggestedName: "recording.moq",
});

const controller = new AbortController();

await recordToFile({
	relayUrl: "https://relay.example",
	broadcastName: "example-broadcast",
	fileHandle,
	signal: controller.signal,
});
```

Abort the supplied controller to stop recording and finalize the file:

```ts
controller.abort();
```

`include` and `exclude` can be used to filter tracks:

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

## In-memory browser recording

`recordToBlob()` is available for short recordings or callers that need a `Blob`.
Temporary section files are still used while recording, but the completed
recording is returned as an in-memory `Blob`.

```ts
import { recordToBlob } from "@cathode-ray-tube/moq-file/browser";

const blob = await recordToBlob({
	relayUrl: "https://relay.example",
	broadcastName: "example-broadcast",
	signal: controller.signal,
});
```

## Browser replay

`replayBlob()` replays a `Blob` created in the browser or loaded by the caller:

```ts
import { replayBlob } from "@cathode-ray-tube/moq-file/browser";

await replayBlob({
	relayUrl: "https://relay.example",
	blob,
});
```

## Node API

The Node entry point provides file-based recording and replay:

```ts
import { record, replay } from "@cathode-ray-tube/moq-file/node";

const controller = new AbortController();

await record({
	relayUrl: "https://relay.example",
	broadcastName: "example-broadcast",
	output: "./recording.moq",
	signal: controller.signal,
});

await replay({
	relayUrl: "https://relay.example",
	file: "./recording.moq",
});
```

Check the exported `RecordOptions` and `ReplayOptions` types for the complete
option sets.

## Core container utilities

The core entry point exports the MOQFILE container encoders, decoders, and
reader helpers:

```ts
import {
	readContainer,
	loadEntries,
	readFramePayload,
} from "@cathode-ray-tube/moq-file/core";
```

The container uses version 2 metadata. Section offsets are relative to the
start of the concatenated section data.

## License

This project is dual-licensed: MIT OR Apache-2.0, choose either. See `LICENSE-MIT` and `LICENSE-APACHE-2.0` in the repository root.
