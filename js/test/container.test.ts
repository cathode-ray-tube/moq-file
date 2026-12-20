import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";

import {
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
import { NodeFileReader } from "../src/node/io.js";
import {
	catalogTrackNames,
	formatDuration,
	safeComponent,
	selected,
} from "../src/core/tracks.js";

function concat(parts: readonly Uint8Array[]): Uint8Array {
	const result = new Uint8Array(
		parts.reduce((length, part) => length + part.length, 0),
	);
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
	sections: Array<{ name: string; offset: number; length: number }>,
): Promise<Uint8Array> {
	const reader = new Uint8ArrayReader(concat([header, data]));
	const hashedSections = [
		await hashRange(reader, "header-metadata", 0, header.byteLength),
		...await Promise.all(
			sections.map((section) =>
				hashRange(
					reader,
					section.name,
					header.byteLength + section.offset,
					section.length,
				),
			),
		),
	];
	const root = await merkleRoot(hashedSections);

	return encodeContainerTrailer({
		sections: hashedSections,
		merkle_root: toHex(root),
	});
}

async function withTempDir(
	run: (directory: string) => Promise<void>,
): Promise<void> {
	const directory = await mkdtemp(path.join(os.tmpdir(), "moq-file-test-"));
	try {
		await run(directory);
	} finally {
		await rm(directory, { recursive: true, force: true });
	}
}

test("safeComponent hex-encodes UTF-8 and handles empty strings", () => {
	assert.equal(safeComponent("audio/main"), "617564696f2f6d61696e");
	assert.equal(safeComponent("café"), "636166c3a9");
	assert.equal(safeComponent(""), "empty");
});

test("selected applies include and exclude filters", () => {
	assert.equal(selected("video", [], []), true);
	assert.equal(selected("video", ["video"], []), true);
	assert.equal(selected("audio", ["video"], []), false);
	assert.equal(selected("video", [], ["video"]), false);
	assert.equal(selected("video", ["video"], ["video"]), false);
});

test("catalogTrackNames collects unique video, audio, and JSON tracks", () => {
	assert.deepEqual(
		catalogTrackNames({
			video: { renditions: { video: {}, shared: {} } },
			audio: { renditions: { audio: {}, shared: {} } },
			json: { tracks: { metadata: {} } },
		}),
		["video", "shared", "audio", "metadata"],
	);
	assert.deepEqual(catalogTrackNames(null), []);
	assert.deepEqual(catalogTrackNames({}), []);
});

test("formatDuration formats minute and hour durations", () => {
	assert.equal(formatDuration(0), "00:00");
	assert.equal(formatDuration(61_000), "01:01");
	assert.equal(formatDuration(3_661_000), "01:01:01");
	assert.equal(formatDuration(-1), "00:00");
	assert.equal(formatDuration(Number.NaN), "00:00");
});

test("container round-trips catalog and indexed track frames", async () => {
	await withTempDir(async (directory) => {
		const outputPath = path.join(directory, "recording.moq");
		const catalogPayload = Buffer.from(
			'{"video":{"renditions":{"video":{}}}}',
		);
		const catalogFrame = encodeFrame(0, catalogPayload);

		const trackPayload = Buffer.from("frame-payload");
		const trackFrame = encodeFrame(42, trackPayload);
		const trackIndex = encodeIndexEntry({
			timestamp: 42,
			offset: 0,
			encodedLength: trackFrame.byteLength,
			groupEnd: true,
		});

		const metadata: Metadata = {
			container_version: 3,
			catalog_format: "hang-catalog-frames",
			catalog: {
				name: "catalog",
				offset: 0,
				length: catalogFrame.byteLength,
			},
			tracks: [
				{
					name: "video",
					index: {
						name: "video:index",
						offset: catalogFrame.byteLength,
						length: trackIndex.byteLength,
					},
					frames: {
						name: "video:frames",
						offset: catalogFrame.byteLength + trackIndex.byteLength,
						length: trackFrame.byteLength,
					},
				},
			],
		};

		const header = encodeContainerHeader(metadata);
		const data = concat([catalogFrame, trackIndex, trackFrame]);
		const trailer = await makeUnsignedTrailer(header, data, [
			{ name: "catalog", offset: 0, length: catalogFrame.byteLength },
			{
				name: "video:index",
				offset: catalogFrame.byteLength,
				length: trackIndex.byteLength,
			},
			{
				name: "video:frames",
				offset: catalogFrame.byteLength + trackIndex.byteLength,
				length: trackFrame.byteLength,
			},
		]);

		await writeFile(
			outputPath,
			Buffer.concat([
				Buffer.from(header),
				Buffer.from(data),
				Buffer.from(trailer),
			]),
		);

		const reader = await NodeFileReader.open(outputPath);
		try {
			const container = await readContainer(reader);
			assert.equal(container.metadata.container_version, 3);
			assert.equal(container.metadata.tracks.length, 1);
			assert.equal(container.metadata.tracks[0]?.name, "video");
			assert.equal(container.manifest.signature, undefined);

			const catalogEntries = await loadEntries(
				reader,
				container.dataOffset,
				container.metadata.catalog,
			);
			assert.equal(catalogEntries.length, 1);
			assert.deepEqual(
				[
					...(await readFramePayload(
						reader,
						container.dataOffset,
						container.metadata.catalog,
						catalogEntries[0]!,
					)),
				],
				[...catalogPayload],
			);

			const track = container.metadata.tracks[0]!;
			const entries = await loadEntries(
				reader,
				container.dataOffset,
				track.frames,
				track.index,
			);
			assert.deepEqual(entries, [
				{
					timestamp: 42,
					offset: 0,
					encodedLength: trackFrame.byteLength,
					groupEnd: true,
				},
			]);
			assert.deepEqual(
				[
					...(await readFramePayload(
						reader,
						container.dataOffset,
						track.frames,
						entries[0]!,
					)),
				],
				[...trackPayload],
			);
		} finally {
			await reader.close();
		}
	});
});

test("readContainer rejects invalid magic", async () => {
	await withTempDir(async (directory) => {
		const filePath = path.join(directory, "invalid.moq");
		const invalidHeader = Buffer.alloc(19);
		Buffer.from("not-a-moq-file").copy(invalidHeader);
		await writeFile(filePath, invalidHeader);

		const reader = await NodeFileReader.open(filePath);
		try {
			await assert.rejects(
				() => readContainer(reader),
				/not a MOQFILE container/,
			);
		} finally {
			await reader.close();
		}
	});
});

test("readContainer rejects unsupported versions and invalid metadata JSON", async () => {
	await withTempDir(async (directory) => {
		const unsupportedPath = path.join(directory, "unsupported.moq");
		await writeFile(
			unsupportedPath,
			Buffer.concat([
				Buffer.from("MOQFILE"),
				Buffer.from(encodeU32(4)),
				Buffer.from(encodeU64(0)),
			]),
		);

		const unsupportedReader = await NodeFileReader.open(unsupportedPath);
		try {
			await assert.rejects(
				() => readContainer(unsupportedReader),
				/unsupported container version/,
			);
		} finally {
			await unsupportedReader.close();
		}

		const invalidJsonPath = path.join(directory, "invalid-json.moq");
		const invalidJson = Buffer.from("{");
		await writeFile(
			invalidJsonPath,
			Buffer.concat([
				Buffer.from("MOQFILE"),
				Buffer.from(encodeU32(3)),
				Buffer.from(encodeU64(invalidJson.byteLength)),
				invalidJson,
			]),
		);

		const invalidJsonReader = await NodeFileReader.open(invalidJsonPath);
		try {
			await assert.rejects(
				() => readContainer(invalidJsonReader),
				/invalid container metadata JSON/,
			);
		} finally {
			await invalidJsonReader.close();
		}
	});
});

test("loadEntries rejects malformed index lengths and flags", async () => {
	await withTempDir(async (directory) => {
		const indexPath = path.join(directory, "index.bin");

		await writeFile(indexPath, Buffer.from([1, 2, 3]));
		const shortReader = await NodeFileReader.open(indexPath);
		try {
			await assert.rejects(
				() =>
					loadEntries(
						shortReader,
						0,
						{ name: "frames", offset: 0, length: 16 },
						{ name: "index", offset: 0, length: 3 },
					),
				/index length is not a multiple of entry size/,
			);
		} finally {
			await shortReader.close();
		}

		const frame = encodeFrame(1, Buffer.from("x"));
		const index = encodeIndexEntry({
			timestamp: 1,
			offset: 0,
			encodedLength: frame.byteLength,
			groupEnd: true,
		});
		index[24] = 2;
		await writeFile(indexPath, index);

		const badFlagReader = await NodeFileReader.open(indexPath);
		try {
			await assert.rejects(
				() =>
					loadEntries(
						badFlagReader,
						0,
						{ name: "frames", offset: 0, length: frame.byteLength },
						{ name: "index", offset: 0, length: index.byteLength },
					),
				/invalid group-end flag/,
			);
		} finally {
			await badFlagReader.close();
		}
	});
});

test("readFramePayload rejects an index that does not match the frame", async () => {
	await withTempDir(async (directory) => {
		const filePath = path.join(directory, "frame.bin");
		const frame = encodeFrame(42, Buffer.from("payload"));
		await writeFile(filePath, frame);

		const reader = await NodeFileReader.open(filePath);
		try {
			await assert.rejects(
				() =>
					readFramePayload(
						reader,
						0,
						{ name: "frames", offset: 0, length: frame.byteLength },
						{
							timestamp: 43,
							offset: 0,
							encodedLength: frame.byteLength,
							groupEnd: true,
						},
					),
				/frame does not match index/,
			);
		} finally {
			await reader.close();
		}
	});
});
