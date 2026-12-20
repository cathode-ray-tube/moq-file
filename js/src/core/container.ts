import {
	CONTAINER_VERSION,
	INTEGRITY_MAGIC,
	merkleRoot,
	type IntegrityManifest,
	type SignatureAlgorithm,
	type SignatureManifest,
	hashRange,
	verifySignature,
} from "./integrity.js";
import { checkRange, type RandomAccessReader } from "./io.js";

const MAGIC = new TextEncoder().encode("MOQFILE");
const HEADER_SIZE = 19;
const TRAILER_HEADER_SIZE = 15;
const FRAME_HEADER_SIZE = 16;
const INDEX_ENTRY_SIZE = 25;

export type SectionDescriptor = {
	name: string;
	offset: number;
	length: number;
};

export type TrackMetadata = {
	name: string;
	index: SectionDescriptor;
	frames: SectionDescriptor;
};

export type Metadata = {
	container_version: number;
	catalog_format: string;
	catalog: SectionDescriptor;
	tracks: TrackMetadata[];
};

export type IndexEntry = {
	timestamp: number;
	offset: number;
	encodedLength: number;
	groupEnd: boolean;
};

export type Container = {
	metadata: Metadata;
	dataOffset: number;
	manifest: IntegrityManifest;
};

export type ReplayOptions = {
	verify?: boolean;
	publicKey?: {
		algorithm: SignatureAlgorithm;
		key: Uint8Array | string;
	};
};

function decodeU32(bytes: Uint8Array, offset = 0): number {
	checkRange(offset, 4, bytes.length);
	return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
		.getUint32(offset, false);
}

function decodeU64(bytes: Uint8Array, offset = 0): number {
	checkRange(offset, 8, bytes.length);
	const value = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
		.getBigUint64(offset, false);
	if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
		throw new RangeError("value exceeds JavaScript's safe integer range");
	}
	return Number(value);
}

function encodeU32(value: number): Uint8Array {
	if (!Number.isInteger(value) || value < 0 || value > 0xffff_ffff) {
		throw new RangeError("u32 value is out of range");
	}
	const result = new Uint8Array(4);
	new DataView(result.buffer).setUint32(0, value, false);
	return result;
}

function encodeU64(value: number): Uint8Array {
	if (!Number.isSafeInteger(value) || value < 0) {
		throw new RangeError("u64 value is outside JavaScript's safe integer range");
	}
	const result = new Uint8Array(8);
	new DataView(result.buffer).setBigUint64(0, BigInt(value), false);
	return result;
}

function concat(parts: readonly Uint8Array[]): Uint8Array {
	const result = new Uint8Array(parts.reduce((n, part) => n + part.length, 0));
	let offset = 0;
	for (const part of parts) {
		result.set(part, offset);
		offset += part.length;
	}
	return result;
}

function validateDescriptor(value: unknown, label: string): asserts value is SectionDescriptor {
	if (!value || typeof value !== "object") throw new Error(`invalid ${label} descriptor`);
	const descriptor = value as SectionDescriptor;
	if (
		typeof descriptor.name !== "string" ||
		!Number.isSafeInteger(descriptor.offset) ||
		!Number.isSafeInteger(descriptor.length) ||
		descriptor.offset < 0 ||
		descriptor.length < 0 ||
		!Number.isSafeInteger(descriptor.offset + descriptor.length)
	) {
		throw new Error(`invalid ${label} descriptor`);
	}
}

function validateMetadata(metadata: Metadata): number {
	if (
		!metadata ||
		metadata.container_version !== CONTAINER_VERSION ||
		typeof metadata.catalog_format !== "string" ||
		!Array.isArray(metadata.tracks)
	) {
		throw new Error("invalid v3 container metadata");
	}

	validateDescriptor(metadata.catalog, "catalog");
	const descriptors = [metadata.catalog];

	for (const track of metadata.tracks) {
		if (!track || typeof track.name !== "string") {
			throw new Error("invalid track metadata");
		}
		validateDescriptor(track.index, "index");
		validateDescriptor(track.frames, "frames");
		descriptors.push(track.index, track.frames);
	}

	const ordered = [...descriptors].sort((a, b) => a.offset - b.offset);
	let next = 0;
	for (const descriptor of ordered) {
		if (descriptor.offset !== next) {
			throw new Error("container sections are not contiguous");
		}
		next += descriptor.length;
		if (!Number.isSafeInteger(next)) throw new RangeError("section range overflow");
	}
	return next;
}

function validateManifest(
	manifest: IntegrityManifest,
	metadata: Metadata,
	dataOffset: number,
): void {
	if (!manifest || !Array.isArray(manifest.sections) || typeof manifest.merkle_root !== "string") {
		throw new Error("invalid integrity manifest");
	}

	const expected: Array<{ name: string; offset: number; length: number }> = [
		{ name: "header-metadata", offset: 0, length: dataOffset },
		{
			name: metadata.catalog.name,
			offset: dataOffset + metadata.catalog.offset,
			length: metadata.catalog.length,
		},
	];

	for (const track of metadata.tracks) {
		expected.push(
			{
				name: track.index.name,
				offset: dataOffset + track.index.offset,
				length: track.index.length,
			},
			{
				name: track.frames.name,
				offset: dataOffset + track.frames.offset,
				length: track.frames.length,
			},
		);
	}

	if (expected.length !== manifest.sections.length) {
		throw new Error("manifest section count does not match metadata");
	}
	const seen = new Set<string>();
	for (const item of expected) {
		const found = manifest.sections.find((section) => section.name === item.name);
		if (!found || found.offset !== item.offset || found.length !== item.length) {
			throw new Error(`manifest range mismatch for "${item.name}"`);
		}
		if (seen.has(item.name)) throw new Error("duplicate section name");
		seen.add(item.name);
	}
}

function parseJson<T>(bytes: Uint8Array, label: string): T {
	try {
		return JSON.parse(new TextDecoder().decode(bytes)) as T;
	} catch {
		throw new Error(`invalid ${label} JSON`);
	}
}

async function readExact(
	reader: RandomAccessReader,
	offset: number,
	length: number,
): Promise<Uint8Array> {
	const bytes = await reader.read(offset, length);
	if (bytes.byteLength !== length) {
		throw new Error("truncated container");
	}
	return bytes;
}

export async function readContainer(
	reader: RandomAccessReader,
	options: ReplayOptions = {},
): Promise<Container> {
	const verify = options.verify ?? true;
	if (!verify && options.publicKey) {
		throw new Error("cannot supply a public key when verification is disabled");
	}

	const fileSize = await reader.size();
	if (fileSize < HEADER_SIZE) throw new Error("truncated MOQFILE header");

	const header = await readExact(reader, 0, HEADER_SIZE);
	for (let i = 0; i < MAGIC.length; i++) {
		if (header[i] !== MAGIC[i]) throw new Error("not a MOQFILE container");
	}
	if (decodeU32(header, 7) !== CONTAINER_VERSION) {
		throw new Error("unsupported container version");
	}

	const metadataLength = decodeU64(header, 11);
	if (metadataLength > fileSize - HEADER_SIZE) {
		throw new Error("truncated container metadata");
	}
	const dataOffset = HEADER_SIZE + metadataLength;
	const metadata = parseJson<Metadata>(
		await readExact(reader, HEADER_SIZE, metadataLength),
		"container metadata",
	);
	if (metadata.container_version !== CONTAINER_VERSION) {
		throw new Error("metadata/container version mismatch");
	}

	const sectionsLength = validateMetadata(metadata);
	const trailerOffset = dataOffset + sectionsLength;
	if (trailerOffset > fileSize || fileSize - trailerOffset < TRAILER_HEADER_SIZE) {
		throw new Error("missing integrity trailer");
	}

	const trailerHeader = await readExact(reader, trailerOffset, TRAILER_HEADER_SIZE);
	for (let i = 0; i < INTEGRITY_MAGIC.length; i++) {
		if (trailerHeader[i] !== INTEGRITY_MAGIC[i]) {
			throw new Error("invalid integrity trailer marker");
		}
	}
	const manifestLength = decodeU64(trailerHeader, 7);
	const manifestOffset = trailerOffset + TRAILER_HEADER_SIZE;
	if (manifestLength !== fileSize - manifestOffset) {
		throw new Error("integrity manifest length does not match file size");
	}

	const manifest = parseJson<IntegrityManifest>(
		await readExact(reader, manifestOffset, manifestLength),
		"integrity manifest",
	);
	validateManifest(manifest, metadata, dataOffset);

	if (verify) {
		const actual = [];
		for (const section of manifest.sections) {
			actual.push(await hashRange(reader, section.name, section.offset, section.length));
			if (actual.at(-1)!.hash !== section.hash) {
				throw new Error(`integrity hash mismatch for "${section.name}"`);
			}
		}

		const root = await merkleRoot(actual);
		const encodedRoot = Array.from(root, (byte) => byte.toString(16).padStart(2, "0")).join("");
		if (encodedRoot !== manifest.merkle_root) {
			throw new Error("integrity Merkle root mismatch");
		}

		if (options.publicKey) {
			if (!manifest.signature) throw new Error("trusted public key supplied for unsigned file");
			if (options.publicKey.algorithm !== manifest.signature.algorithm) {
				throw new Error("supplied public-key algorithm does not match manifest");
			}
			const supplied = typeof options.publicKey.key === "string"
				? options.publicKey.key.toLowerCase()
				: Array.from(options.publicKey.key, (byte) => byte.toString(16).padStart(2, "0")).join("");
			if (supplied !== manifest.signature.public_key) {
				throw new Error("supplied public key does not match manifest key");
			}
		}

		if (manifest.signature && !(await verifySignature(manifest.signature, root))) {
			throw new Error("container signature verification failed");
		}
	}

	return { metadata, dataOffset, manifest };
}

export async function loadEntries(
	reader: RandomAccessReader,
	dataOffset: number,
	section: SectionDescriptor,
	index?: SectionDescriptor,
): Promise<IndexEntry[]> {
	const entries: IndexEntry[] = [];

	if (index) {
		if (index.length % INDEX_ENTRY_SIZE !== 0) {
			throw new Error("index length is not a multiple of entry size");
		}
		const bytes = await reader.read(dataOffset + index.offset, index.length);
		for (let offset = 0; offset < bytes.length; offset += INDEX_ENTRY_SIZE) {
			const flag = bytes[offset + 24]!;
			if (flag > 1) throw new Error("invalid group-end flag");
			const entry = {
				timestamp: decodeU64(bytes, offset),
				offset: decodeU64(bytes, offset + 8),
				encodedLength: decodeU64(bytes, offset + 16),
				groupEnd: flag === 1,
			};
			if (
				entry.encodedLength < FRAME_HEADER_SIZE ||
				entry.offset > section.length ||
				entry.encodedLength > section.length - entry.offset
			) {
				throw new Error("frame index is outside its section");
			}
			entries.push(entry);
		}
		return entries;
	}

	let offset = 0;
	while (offset < section.length) {
		if (section.length - offset < FRAME_HEADER_SIZE) {
			throw new Error("truncated catalog frame header");
		}
		const header = await reader.read(
			dataOffset + section.offset + offset,
			FRAME_HEADER_SIZE,
		);
		const timestamp = decodeU64(header, 0);
		const payloadLength = decodeU64(header, 8);
		const encodedLength = FRAME_HEADER_SIZE + payloadLength;
		if (encodedLength > section.length - offset) throw new Error("truncated catalog frame");
		entries.push({ timestamp, offset, encodedLength, groupEnd: true });
		offset += encodedLength;
	}
	return entries;
}

export async function readFramePayload(
	reader: RandomAccessReader,
	dataOffset: number,
	section: SectionDescriptor,
	entry: IndexEntry,
): Promise<Uint8Array> {
	if (
		!Number.isSafeInteger(entry.offset) ||
		!Number.isSafeInteger(entry.encodedLength) ||
		entry.offset < 0 ||
		entry.encodedLength < FRAME_HEADER_SIZE ||
		entry.offset > section.length ||
		entry.encodedLength > section.length - entry.offset
	) {
		throw new Error("frame index is outside its section");
	}
	const start = dataOffset + section.offset + entry.offset;
	const header = await reader.read(start, FRAME_HEADER_SIZE);
	const timestamp = decodeU64(header, 0);
	const payloadLength = decodeU64(header, 8);
	if (
		timestamp !== entry.timestamp ||
		FRAME_HEADER_SIZE + payloadLength !== entry.encodedLength
	) {
		throw new Error("frame does not match index");
	}
	return reader.read(start + FRAME_HEADER_SIZE, payloadLength);
}

export function encodeFrame(timestamp: number, payload: Uint8Array): Uint8Array {
	return concat([encodeU64(timestamp), encodeU64(payload.length), payload]);
}

export function encodeIndexEntry(entry: IndexEntry): Uint8Array {
	return concat([
		encodeU64(entry.timestamp),
		encodeU64(entry.offset),
		encodeU64(entry.encodedLength),
		new Uint8Array([entry.groupEnd ? 1 : 0]),
	]);
}

export function encodeContainerHeader(metadata: Metadata): Uint8Array {
	const json = new TextEncoder().encode(JSON.stringify(metadata));
	return concat([MAGIC, encodeU32(CONTAINER_VERSION), encodeU64(json.length), json]);
}

export function encodeContainerTrailer(manifest: IntegrityManifest): Uint8Array {
	const json = new TextEncoder().encode(JSON.stringify(manifest));
	return concat([INTEGRITY_MAGIC, encodeU64(json.length), json]);
}

export { encodeU32, encodeU64, decodeU32, decodeU64 };


