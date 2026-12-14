import { createReadStream, createWriteStream } from "node:fs";
import { mkdir, open, readFile, stat } from "node:fs/promises";
import path from "node:path";
import { pipeline } from "node:stream/promises";

const MAGIC = Buffer.from("MOQFILE");
const VERSION = 2;
const TRAILER = Buffer.from("MOQHASH");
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

export type SectionInput = {
	name: string;
	path: string;
};

export type RecordingTrackInput = {
	name: string;
	indexPath: string;
	framesPath: string;
};

export type Container = {
	metadata: Metadata;
	dataOffset: number;
};

export function encodeU64(value: number): Buffer {
	if (!Number.isSafeInteger(value) || value < 0) {
		throw new Error(`u64 value is out of range: ${value}`);
	}

	const buffer = Buffer.alloc(8);
	buffer.writeBigUInt64BE(BigInt(value));
	return buffer;
}

export function decodeU64(buffer: Buffer, offset = 0): number {
	const value = buffer.readBigUInt64BE(offset);
	if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
		throw new Error("value exceeds JavaScript's safe integer range");
	}
	return Number(value);
}

export function encodeFrame(timestamp: number, payload: Uint8Array): Buffer {
	const body = Buffer.from(payload);
	return Buffer.concat([encodeU64(timestamp), encodeU64(body.length), body]);
}

export function encodeIndexEntry(entry: IndexEntry): Buffer {
	const flag = Buffer.from([entry.groupEnd ? 1 : 0]);
	return Buffer.concat([
		encodeU64(entry.timestamp),
		encodeU64(entry.offset),
		encodeU64(entry.encodedLength),
		flag,
	]);
}

export async function writeSingleFrame(
	filePath: string,
	timestamp: number,
	payload: Uint8Array,
): Promise<void> {
	await mkdir(path.dirname(filePath), { recursive: true });
	await open(filePath, "w").then(async (file) => {
		try {
			await file.writeFile(encodeFrame(timestamp, payload));
		} finally {
			await file.close();
		}
	});
}

export async function finalizeContainer(
	outputPath: string,
	catalogPath: string,
	tracks: RecordingTrackInput[],
): Promise<void> {
	const sections: SectionInput[] = [{ name: "catalog", path: catalogPath }];

	for (const track of tracks) {
		sections.push(
			{ name: `${track.name}:index`, path: track.indexPath },
			{ name: `${track.name}:frames`, path: track.framesPath },
		);
	}

	let offset = 0;
	const descriptors = new Map<string, SectionDescriptor>();

	for (const section of sections) {
		const length = (await stat(section.path)).size;
		descriptors.set(section.name, { name: section.name, offset, length });
		offset += length;
	}

	const catalog = descriptors.get("catalog");
	if (!catalog) throw new Error("missing catalog section");

	const trackMetadata = tracks.map((track) => {
		const index = descriptors.get(`${track.name}:index`);
		const frames = descriptors.get(`${track.name}:frames`);
		if (!index || !frames) throw new Error(`missing section for track ${track.name}`);
		return { name: track.name, index, frames };
	});

	const metadata: Metadata = {
		container_version: VERSION,
		catalog_format: "hang-catalog-frames",
		catalog,
		tracks: trackMetadata,
	};

	const json = Buffer.from(JSON.stringify(metadata));
	const header = Buffer.concat([MAGIC, u32(VERSION), encodeU64(json.length), json]);

	await mkdir(path.dirname(outputPath), { recursive: true });
	const output = createWriteStream(outputPath);
	output.write(header);

	for (const section of sections) {
		await pipeline(createReadStream(section.path), output, { end: false });
	}

	output.end(Buffer.concat([TRAILER, encodeU64(0)]));
	await new Promise<void>((resolve, reject) => {
		output.once("finish", resolve);
		output.once("error", reject);
	});
}

function u32(value: number): Buffer {
	const buffer = Buffer.alloc(4);
	buffer.writeUInt32BE(value);
	return buffer;
}

export async function readContainer(filePath: string): Promise<Container> {
	const file = await open(filePath, "r");
	try {
		const header = Buffer.alloc(19);
		await file.read(header, 0, header.length, 0);

		if (!header.subarray(0, 7).equals(MAGIC)) {
			throw new Error("not a MOQFILE container");
		}
		if (header.readUInt32BE(7) !== VERSION) {
			throw new Error("unsupported container version");
		}

		const metadataLength = decodeU64(header, 11);
		const metadataBytes = Buffer.alloc(metadataLength);
		await file.read(metadataBytes, 0, metadataLength, 19);

		const metadata = JSON.parse(metadataBytes.toString("utf8")) as Metadata;
		if (metadata.container_version !== VERSION) {
			throw new Error("metadata/container version mismatch");
		}
		return { metadata, dataOffset: 19 + metadataLength };
	} finally {
		await file.close();
	}
}

export async function loadEntries(
	filePath: string,
	dataOffset: number,
	section: SectionDescriptor,
	index?: SectionDescriptor,
): Promise<IndexEntry[]> {
	const file = await open(filePath, "r");
	try {
		if (index) {
			if (index.length % INDEX_ENTRY_SIZE !== 0) {
				throw new Error("index length is not a multiple of entry size");
			}

			const bytes = Buffer.alloc(index.length);
			await file.read(bytes, 0, bytes.length, dataOffset + index.offset);

			const entries: IndexEntry[] = [];
			for (let offset = 0; offset < bytes.length; offset += INDEX_ENTRY_SIZE) {
				const groupEnd = bytes[offset + 24];
				if (groupEnd > 1) throw new Error("invalid group-end flag");
				entries.push({
					timestamp: decodeU64(bytes, offset),
					offset: decodeU64(bytes, offset + 8),
					encodedLength: decodeU64(bytes, offset + 16),
					groupEnd: groupEnd === 1,
				});
			}
			return entries;
		}

		// Catalog sections are a sequence of encoded frames.
		const entries: IndexEntry[] = [];
		let offset = 0;

		while (offset < section.length) {
			const header = Buffer.alloc(16);
			await file.read(header, 0, 16, dataOffset + section.offset + offset);

			const timestamp = decodeU64(header, 0);
			const payloadLength = decodeU64(header, 8);
			const encodedLength = 16 + payloadLength;

			if (encodedLength > section.length - offset) {
				throw new Error("truncated catalog frame");
			}
			entries.push({ timestamp, offset, encodedLength, groupEnd: true });
			offset += encodedLength;
		}
		return entries;
	} finally {
		await file.close();
	}
}

export async function readFramePayload(
	filePath: string,
	dataOffset: number,
	section: SectionDescriptor,
	entry: IndexEntry,
): Promise<Buffer> {
	const file = await open(filePath, "r");
	try {
		const header = Buffer.alloc(16);
		const start = dataOffset + section.offset + entry.offset;
		await file.read(header, 0, 16, start);

		const timestamp = decodeU64(header, 0);
		const length = decodeU64(header, 8);
		if (timestamp !== entry.timestamp || 16 + length !== entry.encodedLength) {
			throw new Error("frame does not match index");
		}

		const payload = Buffer.alloc(length);
		await file.read(payload, 0, length, start + 16);
		return payload;
	} finally {
		await file.close();
	}
}
