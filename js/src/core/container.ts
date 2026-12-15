import { checkRange, type RandomAccessReader } from "./io.js";

const MAGIC = new TextEncoder().encode("MOQFILE");
const TRAILER = new TextEncoder().encode("MOQHASH");
const VERSION = 2;
const HEADER_SIZE = 19;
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
};

function concatBytes(chunks: readonly Uint8Array[]): Uint8Array {
	const length = chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
	const result = new Uint8Array(length);
	let offset = 0;

	for (const chunk of chunks) {
		result.set(chunk, offset);
		offset += chunk.byteLength;
	}

	return result;
}

function assertSafeInteger(value: number, label: string): void {
	if (!Number.isSafeInteger(value) || value < 0) {
		throw new RangeError(`${label} is outside the supported range: ${value}`);
	}
}

export function encodeU32(value: number): Uint8Array {
	if (!Number.isInteger(value) || value < 0 || value > 0xffff_ffff) {
		throw new RangeError(`u32 value is out of range: ${value}`);
	}

	const bytes = new Uint8Array(4);
	new DataView(bytes.buffer).setUint32(0, value, false);
	return bytes;
}

export function decodeU32(bytes: Uint8Array, offset = 0): number {
	checkRange(offset, 4, bytes.byteLength);
	return new DataView(
		bytes.buffer,
		bytes.byteOffset,
		bytes.byteLength,
	).getUint32(offset, false);
}

export function encodeU64(value: number): Uint8Array {
	assertSafeInteger(value, "u64 value");

	const bytes = new Uint8Array(8);
	new DataView(bytes.buffer).setBigUint64(0, BigInt(value), false);
	return bytes;
}

export function decodeU64(bytes: Uint8Array, offset = 0): number {
	checkRange(offset, 8, bytes.byteLength);
	const value = new DataView(
		bytes.buffer,
		bytes.byteOffset,
		bytes.byteLength,
	).getBigUint64(offset, false);

	if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
		throw new RangeError("value exceeds JavaScript's safe integer range");
	}
	return Number(value);
}

export function encodeFrame(
	timestamp: number,
	payload: Uint8Array,
): Uint8Array {
	return concatBytes([
		encodeU64(timestamp),
		encodeU64(payload.byteLength),
		payload,
	]);
}

export function encodeIndexEntry(entry: IndexEntry): Uint8Array {
	return concatBytes([
		encodeU64(entry.timestamp),
		encodeU64(entry.offset),
		encodeU64(entry.encodedLength),
		new Uint8Array([entry.groupEnd ? 1 : 0]),
	]);
}

/**
 * Reads and validates the fixed header and JSON metadata. Section offsets are
 * relative to the beginning of the concatenated section data, as in v2.
 */
export async function readContainer(
	reader: RandomAccessReader,
): Promise<Container> {
	const size = await reader.size();
	if (size < HEADER_SIZE) throw new Error("truncated MOQFILE header");

	const header = await reader.read(0, HEADER_SIZE);
	for (let i = 0; i < MAGIC.byteLength; i++) {
		if (header[i] !== MAGIC[i]) throw new Error("not a MOQFILE container");
	}

	if (decodeU32(header, 7) !== VERSION) {
		throw new Error("unsupported container version");
	}

	const metadataLength = decodeU64(header, 11);
	if (metadataLength > size - HEADER_SIZE) {
		throw new Error("truncated container metadata");
	}

	const metadataBytes = await reader.read(HEADER_SIZE, metadataLength);
	let metadata: Metadata;

	try {
		metadata = JSON.parse(new TextDecoder().decode(metadataBytes)) as Metadata;
	} catch {
		throw new Error("invalid container metadata JSON");
	}

	if (metadata.container_version !== VERSION) {
		throw new Error("metadata/container version mismatch");
	}

	validateMetadata(metadata, size - HEADER_SIZE - metadataLength);

	return {
		metadata,
		dataOffset: HEADER_SIZE + metadataLength,
	};
}

function validateMetadata(metadata: Metadata, sectionDataSize: number): void {
	if (!metadata || !metadata.catalog || !Array.isArray(metadata.tracks)) {
		throw new Error("invalid container metadata");
	}

	const sections = [metadata.catalog];
	for (const track of metadata.tracks) {
		if (!track || !track.index || !track.frames) {
			throw new Error("invalid track metadata");
		}
		sections.push(track.index, track.frames);
	}

	for (const section of sections) {
		if (
			!Number.isSafeInteger(section.offset) ||
			!Number.isSafeInteger(section.length) ||
			section.offset < 0 ||
			section.length < 0 ||
			section.offset + section.length > sectionDataSize
		) {
			throw new Error(`invalid section bounds: ${section.name}`);
		}
	}
}

export async function loadEntries(
	reader: RandomAccessReader,
	dataOffset: number,
	section: SectionDescriptor,
	index?: SectionDescriptor,
): Promise<IndexEntry[]> {
	if (index) {
		if (index.length % INDEX_ENTRY_SIZE !== 0) {
			throw new Error("index length is not a multiple of entry size");
		}

		const bytes = await reader.read(
			dataOffset + index.offset,
			index.length,
		);
		const entries: IndexEntry[] = [];

		for (let offset = 0; offset < bytes.byteLength; offset += INDEX_ENTRY_SIZE) {
			const groupEnd = bytes[offset + 24];
			if (groupEnd !== 0 && groupEnd !== 1) {
				throw new Error("invalid group-end flag");
			}

			const timestamp = decodeU64(bytes, offset);
			const frameOffset = decodeU64(bytes, offset + 8);
			const encodedLength = decodeU64(bytes, offset + 16);

			if (
				encodedLength < FRAME_HEADER_SIZE ||
				frameOffset > section.length ||
				encodedLength > section.length - frameOffset
			) {
				throw new Error("frame index is outside its section");
			}

			entries.push({
				timestamp,
				offset: frameOffset,
				encodedLength,
				groupEnd: groupEnd === 1,
			});
		}

		return entries;
	}

	// Catalog sections contain a sequence of encoded frames.
	const entries: IndexEntry[] = [];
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

		if (encodedLength > section.length - offset) {
			throw new Error("truncated catalog frame");
		}

		entries.push({
			timestamp,
			offset,
			encodedLength,
			groupEnd: true,
		});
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
		entry.offset + entry.encodedLength > section.length
	) {
		throw new Error("frame index is outside its section");
	}

	const start = dataOffset + section.offset + entry.offset;
	const header = await reader.read(start, FRAME_HEADER_SIZE);
	const timestamp = decodeU64(header, 0);
	const length = decodeU64(header, 8);

	if (
		timestamp !== entry.timestamp ||
		FRAME_HEADER_SIZE + length !== entry.encodedLength
	) {
		throw new Error("frame does not match index");
	}

	return reader.read(start + FRAME_HEADER_SIZE, length);
}

/**
 * Creates the v2 header bytes. Platform-specific writers append the section
 * bytes and trailer after this header.
 */
export function encodeContainerHeader(metadata: Metadata): Uint8Array {
	const json = new TextEncoder().encode(JSON.stringify(metadata));

	return concatBytes([
		MAGIC,
		encodeU32(VERSION),
		encodeU64(json.byteLength),
		json,
	]);
}

export function encodeContainerTrailer(): Uint8Array {
	return concatBytes([TRAILER, encodeU64(0)]);
}
