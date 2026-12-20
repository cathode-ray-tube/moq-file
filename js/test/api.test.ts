import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";

import {
	decodeU32,
	decodeU64,
	encodeContainerHeader,
	encodeContainerTrailer,
	encodeFrame,
	encodeIndexEntry,
	encodeU32,
	encodeU64,
	loadEntries,
	readContainer,
	readFramePayload,
	type Metadata,
} from "../src/core/container.js";
import { hashRange, merkleRoot } from "../src/core/integrity.js";
import { Uint8ArrayReader } from "../src/core/io.js";
import { catalogTrackNames, formatDuration } from "../src/core/tracks.js";
import { BlobReader, BlobSink } from "../src/browser/io.js";
import { NodeFileReader, NodeFileSink } from "../src/node/io.js";

function concat(parts: readonly Uint8Array[]): Uint8Array {
	const result = new Uint8Array(parts.reduce((length, part) => length + part.length, 0));
	let offset = 0;
	for (const part of parts) {
		result.set(part, offset);
		offset += part.length;
	}
	return result;
}

function toHex(bytes: Uint8Array): string {
	return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

async function makeUnsignedTrailer(
	header: Uint8Array,
	data: Uint8Array,
): Promise<Uint8Array> {
	const reader = new Uint8ArrayReader(concat([header, data]));
	const sections = [
		await hashRange(reader, "header-metadata", 0, header.byteLength),
		await hashRange(reader, "catalog", header.byteLength, data.byteLength),
	];
	const root = await merkleRoot(sections);

	return encodeContainerTrailer({
		sections,
		merkle_root: toHex(root),
	});
}

test("integer encoders use big-endian bytes and validate ranges", () => {
	assert.deepEqual([...encodeU32(0x12345678)], [0x12, 0x34, 0x56, 0x78]);
	assert.equal(decodeU32(encodeU32(0x12345678)), 0x12345678);

	assert.deepEqual(
		[...encodeU64(0x01020304050607)],
		[0, 1, 2, 3, 4, 5, 6, 7],
	);
	assert.equal(
		decodeU64(encodeU64(Number.MAX_SAFE_INTEGER)),
		Number.MAX_SAFE_INTEGER,
	);

	assert.throws(() => encodeU32(-1), RangeError);
	assert.throws(() => encodeU32(0x1_0000_0000), RangeError);
	assert.throws(() => encodeU64(-1), RangeError);
	assert.throws(() => decodeU32(new Uint8Array(3)), RangeError);
	assert.throws(() => decodeU64(new Uint8Array(7)), RangeError);
});

test("readContainer reads v3 metadata and rejects invalid metadata", async () => {
	const metadata: Metadata = {
		container_version: 3,
		catalog_format: "hang-catalog-frames",
		catalog: { name: "catalog", offset: 0, length: 0 },
		tracks: [],
	};
	const header = encodeContainerHeader(metadata);
	const data = new Uint8Array();
	const trailer = await makeUnsignedTrailer(header, data);
	const containerBytes = concat([header, data, trailer]);
	const container = await readContainer(new Uint8ArrayReader(containerBytes));

	assert.deepEqual(container.metadata, metadata);
	assert.equal(container.dataOffset, header.byteLength);
	assert.equal(container.manifest.signature, undefined);

	const invalidMetadata = new TextEncoder().encode(
		'{"container_version":2,"catalog":{},"tracks":[]}',
	);
	const invalidHeader = new Uint8Array([
		...new TextEncoder().encode("MOQFILE"),
		...encodeU32(3),
		...encodeU64(invalidMetadata.byteLength),
		...invalidMetadata,
	]);
	await assert.rejects(
		() => readContainer(new Uint8ArrayReader(invalidHeader)),
		/metadata\/container version mismatch/,
	);

	await assert.rejects(
		() => readContainer(new Uint8ArrayReader(new TextEncoder().encode("MOQFILE"))),
		/truncated MOQFILE header/,
	);
});

test("loadEntries and readFramePayload handle catalog and indexed frames", async () => {
	const payload = new TextEncoder().encode("frame payload");
	const frame = encodeFrame(123, payload);
	const catalog = new Uint8ArrayReader(frame);

	const catalogSection = { name: "catalog", offset: 0, length: frame.length };
	const [catalogEntry] = await loadEntries(catalog, 0, catalogSection);

	assert.ok(catalogEntry);
	assert.equal(catalogEntry.timestamp, 123);
	assert.deepEqual(
		await readFramePayload(catalog, 0, catalogSection, catalogEntry),
		payload,
	);

	const indexBytes = encodeIndexEntry({
		timestamp: 123,
		offset: 0,
		encodedLength: frame.length,
		groupEnd: true,
	});
	const indexedReader = new Uint8ArrayReader(new Uint8Array([...indexBytes, ...frame]));
	const frameSection = {
		name: "frames",
		offset: indexBytes.length,
		length: frame.length,
	};
	const indexSection = { name: "index", offset: 0, length: indexBytes.length };

	const [entry] = await loadEntries(indexedReader, 0, frameSection, indexSection);
	assert.ok(entry);
	assert.equal(entry.groupEnd, true);
	assert.deepEqual(
		await readFramePayload(indexedReader, 0, frameSection, entry),
		payload,
	);
});

test("loadEntries and readFramePayload reject malformed frame data", async () => {
	const truncatedCatalog = new Uint8ArrayReader(new Uint8Array(15));
	await assert.rejects(
		() =>
			loadEntries(truncatedCatalog, 0, {
				name: "catalog",
				offset: 0,
				length: 15,
			}),
		/truncated catalog frame header/,
	);

	const payload = new TextEncoder().encode("payload");
	const frame = encodeFrame(1, payload);
	const wrongTimestamp = {
		timestamp: 2,
		offset: 0,
		encodedLength: frame.length,
		groupEnd: true,
	};
	await assert.rejects(
		() =>
			readFramePayload(
				new Uint8ArrayReader(frame),
				0,
				{ name: "frames", offset: 0, length: frame.length },
				wrongTimestamp,
			),
		/frame does not match index/,
	);
});

test("catalogTrackNames collects unique video, audio, and JSON track names", () => {
	assert.deepEqual(
		catalogTrackNames({
			video: { renditions: { high: {}, shared: {} } },
			audio: { renditions: { main: {}, shared: {} } },
			json: { tracks: { metadata: {} } },
		}),
		["high", "shared", "main", "metadata"],
	);
	assert.deepEqual(catalogTrackNames(null), []);
	assert.deepEqual(catalogTrackNames({ video: { renditions: [] } }), []);
});

test("formatDuration handles negative and non-finite values", () => {
	assert.equal(formatDuration(-1), "00:00");
	assert.equal(formatDuration(Number.NaN), "00:00");
	assert.equal(formatDuration(Number.POSITIVE_INFINITY), "00:00");
});

test("BlobReader enforces bounds and BlobSink copies writes", async () => {
	const reader = new BlobReader(new Blob(["hello"]));
	assert.equal(new TextDecoder().decode(await reader.read(1, 3)), "ell");
	await assert.rejects(() => reader.read(-1, 1), RangeError);

	const sink = new BlobSink();
	const bytes = new Uint8Array([1, 2, 3]);
	await sink.write(bytes);
	bytes[0] = 9;
	await sink.close();

	assert.deepEqual(
		[...new Uint8Array(await sink.toBlob().arrayBuffer())],
		[1, 2, 3],
	);
	await assert.rejects(
		() => sink.write(new Uint8Array([4])),
		/sink is closed/,
	);
});

test("Node file reader and sink round-trip bytes and enforce lifecycle", async () => {
	const tempDir = await mkdtemp(path.join(os.tmpdir(), "moq-file-io-test-"));
	const filePath = path.join(tempDir, "data.bin");

	try {
		const sink = await NodeFileSink.create(filePath);
		await sink.write(new Uint8Array([1, 2, 3]));
		await sink.close();
		await assert.rejects(
			() => sink.write(new Uint8Array([4])),
			/sink is closed/,
		);

		const reader = await NodeFileReader.open(filePath);
		assert.equal(await reader.size(), 3);
		assert.deepEqual([...await reader.read(1, 2)], [2, 3]);
		await assert.rejects(() => reader.read(2, 2), RangeError);
		await reader.close();

		assert.deepEqual([...await readFile(filePath)], [1, 2, 3]);
	} finally {
		await rm(tempDir, { recursive: true, force: true });
	}
});
