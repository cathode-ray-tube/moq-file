import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";

import {
	encodeFrame,
	encodeIndexEntry,
	finalizeContainer,
	loadEntries,
	readContainer,
	readFramePayload,
	writeSingleFrame,
} from "../src/container.js";
import {
	formatDuration,
	safeComponent,
	selected,
} from "../src/tracks.js";

test("safeComponent hex-encodes UTF-8 and handles empty strings", () => {
	assert.equal(safeComponent("audio/main"), "617564696f2f6d61696e");
	assert.equal(safeComponent(""), "empty");
});

test("selected applies include and exclude filters", () => {
	assert.equal(selected("video", [], []), true);
	assert.equal(selected("video", ["video"], []), true);
	assert.equal(selected("audio", ["video"], []), false);
	assert.equal(selected("video", [], ["video"]), false);
	assert.equal(selected("video", ["video"], ["video"]), false);
});

test("formatDuration formats minute and hour durations", () => {
	assert.equal(formatDuration(0), "00:00");
	assert.equal(formatDuration(61_000), "01:01");
	assert.equal(formatDuration(3_661_000), "01:01:01");
});

test("container round-trips catalog and indexed track frames", async () => {
	const tempDir = await mkdtemp(path.join(os.tmpdir(), "moq-file-test-"));

	try {
		const catalogPath = path.join(tempDir, "catalog.frames");
		const framesPath = path.join(tempDir, "video.frames");
		const indexPath = path.join(tempDir, "video.index");
		const outputPath = path.join(tempDir, "recording.moq");

		const catalogPayload = Buffer.from(
			'{"video":{"renditions":{"video":{}}}}',
		);
		await writeSingleFrame(catalogPath, 0, catalogPayload);

		const payload = Buffer.from("frame-payload");
		const encodedFrame = encodeFrame(42, payload);
		await writeFile(framesPath, encodedFrame);
		await writeFile(
			indexPath,
			encodeIndexEntry({
				timestamp: 42,
				offset: 0,
				encodedLength: encodedFrame.length,
				groupEnd: true,
			}),
		);

		await finalizeContainer(outputPath, catalogPath, [
			{ name: "video", indexPath, framesPath },
		]);

		const container = await readContainer(outputPath);
		assert.equal(container.metadata.container_version, 2);
		assert.equal(container.metadata.tracks.length, 1);
		assert.equal(container.metadata.tracks[0]?.name, "video");

		const catalogEntries = await loadEntries(
			outputPath,
			container.dataOffset,
			container.metadata.catalog,
		);
		assert.equal(catalogEntries.length, 1);

		const catalogFrame = await readFramePayload(
			outputPath,
			container.dataOffset,
			container.metadata.catalog,
			catalogEntries[0]!,
		);
		assert.deepEqual(catalogFrame, catalogPayload);

		const track = container.metadata.tracks[0]!;
		const entries = await loadEntries(
			outputPath,
			container.dataOffset,
			track.frames,
			track.index,
		);
		assert.deepEqual(entries, [
			{
				timestamp: 42,
				offset: 0,
				encodedLength: encodedFrame.length,
				groupEnd: true,
			},
		]);

		const trackPayload = await readFramePayload(
			outputPath,
			container.dataOffset,
			track.frames,
			entries[0]!,
		);
		assert.deepEqual(trackPayload, payload);
	} finally {
		await rm(tempDir, { recursive: true, force: true });
	}
});

test("readContainer rejects invalid magic", async () => {
	const tempDir = await mkdtemp(path.join(os.tmpdir(), "moq-file-test-"));
	const filePath = path.join(tempDir, "invalid.moq");

	try {
		await writeFile(filePath, "not-a-moq-file");
		await assert.rejects(() => readContainer(filePath), /not a MOQFILE container/);
	} finally {
		await rm(tempDir, { recursive: true, force: true });
	}
});
