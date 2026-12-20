import assert from "node:assert/strict";
import test from "node:test";

import {
	encodeContainerHeader,
	encodeContainerTrailer,
	readContainer,
	type Metadata,
} from "../src/core/container.js";
import { hashRange, merkleRoot } from "../src/core/integrity.js";
import { Uint8ArrayReader } from "../src/core/io.js";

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

async function makeContainer(): Promise<{
	bytes: Uint8Array;
	header: Uint8Array;
	dataOffset: number;
}> {
	const metadata: Metadata = {
		container_version: 3,
		catalog_format: "hang-catalog-frames",
		catalog: { name: "catalog", offset: 0, length: 5 },
		tracks: [],
	};

	const header = encodeContainerHeader(metadata);
	const section = new TextEncoder().encode("hello");
	const content = concat([header, section]);
	const reader = new Uint8ArrayReader(content);

	const sections = [
		await hashRange(reader, "header-metadata", 0, header.byteLength),
		await hashRange(reader, "catalog", header.byteLength, section.byteLength),
	];
	const root = await merkleRoot(sections);
	const manifest = {
		sections,
		merkle_root: toHex(root),
	};

	return {
		bytes: concat([content, encodeContainerTrailer(manifest)]),
		header,
		dataOffset: header.byteLength,
	};
}

test("readContainer verifies an unsigned integrity manifest", async () => {
	const { bytes } = await makeContainer();
	const container = await readContainer(new Uint8ArrayReader(bytes));

	assert.equal(container.manifest.signature, undefined);
	assert.equal(container.manifest.sections.length, 2);
	assert.equal(container.manifest.sections[0]?.name, "header-metadata");
	assert.equal(container.manifest.sections[1]?.name, "catalog");
});

test("readContainer rejects a modified section", async () => {
	const { bytes, dataOffset } = await makeContainer();
	bytes[dataOffset] ^= 0xff;

	await assert.rejects(
		() => readContainer(new Uint8ArrayReader(bytes)),
		/integrity hash mismatch for "catalog"/,
	);
});

test("readContainer rejects modified header metadata", async () => {
	const { bytes, header } = await makeContainer();
	const marker = new TextEncoder().encode("hang-catalog-frames");
	const headerOffset = header.findIndex((byte, index) =>
		marker.every(
			(value, markerIndex) => header[index + markerIndex] === value,
		),
	);

	assert.notEqual(headerOffset, -1);
	bytes[headerOffset] ^= 1;

	await assert.rejects(
		() => readContainer(new Uint8ArrayReader(bytes)),
		/integrity hash mismatch for "header-metadata"/,
	);
});

test("readContainer skips integrity verification when verify is false", async () => {
	const { bytes, dataOffset } = await makeContainer();
	bytes[dataOffset] ^= 0xff;

	const container = await readContainer(new Uint8ArrayReader(bytes), {
		verify: false,
	});

	assert.equal(container.manifest.sections[1]?.name, "catalog");
});

test("readContainer rejects a public key for an unsigned manifest", async () => {
	const { bytes } = await makeContainer();

	await assert.rejects(
		() =>
			readContainer(new Uint8ArrayReader(bytes), {
				publicKey: {
					algorithm: "ed25519",
					key: new Uint8Array(),
				},
			}),
		/trusted public key supplied for unsigned file/,
	);
});

test("readContainer rejects a public key when verification is disabled", async () => {
	const { bytes } = await makeContainer();

	await assert.rejects(
		() =>
			readContainer(new Uint8ArrayReader(bytes), {
				verify: false,
				publicKey: {
					algorithm: "ed25519",
					key: new Uint8Array(),
				},
			}),
		/cannot supply a public key when verification is disabled/,
	);
});

