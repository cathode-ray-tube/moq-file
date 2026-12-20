import * as Moq from "@moq/net";
import type { ByteSink } from "../core/io.js";
import {
	encodeContainerHeader,
	encodeContainerTrailer,
	encodeFrame,
	encodeIndexEntry,
	type Metadata,
	type SectionDescriptor,
} from "../core/container.js";
import {
	CONTAINER_VERSION,
	hashBytes,
	merkleRoot,
	signRoot,
	type IntegrityManifest,
	type SignatureAlgorithm,
} from "../core/integrity.js";
import { catalogTrackNames, selected } from "../core/tracks.js";
import {
	BlobSink,
	FileSink,
	OpfsTempDirectory,
	type OpfsTempFile,
} from "./io.js";
import { readTrack, timestampMicros } from "./moq.js";

export type BrowserRecordOptions = {
	relayUrl: string;
	broadcastName: string;
	include?: string[];
	exclude?: string[];
	signal: AbortSignal;
	algorithm?: SignatureAlgorithm;
	/** A 64-character hex seed, or the contents of a labeled seed file. */
	seed?: string;
	/** Read an existing seed file, or persist a newly generated seed to it. */
	seedFileHandle?: FileSystemFileHandle;
};

export type BrowserRecordFileOptions = BrowserRecordOptions & {
	fileHandle: FileSystemFileHandle;
};

type RecordingTrack = {
	name: string;
	index: OpfsTempFile;
	frames: OpfsTempFile;
};

type RecordingSections = {
	catalog: OpfsTempFile;
	tracks: RecordingTrack[];
	tempDirectory: OpfsTempDirectory;
};

function parseSeed(input: string, algorithm: SignatureAlgorithm): Uint8Array {
	const trimmed = input.trim();
	const newline = trimmed.indexOf("\n");
	let seedHex = trimmed;

	if (newline >= 0) {
		const label = trimmed.slice(0, newline).trim().replace(/\r$/, "");
		if (label !== algorithm) {
			throw new Error(`seed algorithm label "${label}" does not match "${algorithm}"`);
		}
		seedHex = trimmed.slice(newline + 1).trim();
	}

	if (!/^[0-9a-fA-F]{64}$/.test(seedHex)) {
		throw new Error("signing seed must contain exactly 64 hexadecimal characters");
	}

	return Uint8Array.from(
		seedHex.match(/.{2}/g)!.map((byte) => Number.parseInt(byte, 16)),
	);
}

async function getSigningSeed(
	options: BrowserRecordOptions,
): Promise<Uint8Array | undefined> {
	if (!options.algorithm) {
		if (options.seed !== undefined || options.seedFileHandle) {
			throw new Error("a signing algorithm is required when supplying a seed");
		}
		return undefined;
	}

	if (options.seed !== undefined && options.seedFileHandle) {
		throw new Error("supply either seed or seedFileHandle, not both");
	}
	if (options.seed !== undefined) return parseSeed(options.seed, options.algorithm);

	if (options.seedFileHandle) {
		const existing = await options.seedFileHandle.getFile();
		const contents = await existing.text();
		if (contents.trim()) return parseSeed(contents, options.algorithm);

		const seed = new Uint8Array(32);
		if (!globalThis.crypto?.getRandomValues) {
			throw new Error("cryptographically secure random number generation is unavailable");
		}
		globalThis.crypto.getRandomValues(seed);

		const writable = await options.seedFileHandle.createWritable();
		try {
			await writable.write(`${options.algorithm}\n${Array.from(seed, (b) =>
				b.toString(16).padStart(2, "0"),
			).join("")}\n`);
			await writable.close();
		} catch (error) {
			await writable.abort(error);
			throw error;
		}
		return seed;
	}

	throw new Error("signing requires seed or seedFileHandle");
}


function waitForAbort(signal: AbortSignal): Promise<void> {
	if (signal.aborted) return Promise.resolve();

	return new Promise((resolve) => {
		signal.addEventListener("abort", () => resolve(), { once: true });
	});
}

async function writeSingleFrame(
	file: OpfsTempFile,
	timestamp: number,
	payload: Uint8Array,
): Promise<void> {
	await file.write(encodeFrame(timestamp, payload));
	await file.close();
}

async function finalizeContainer(
	sections: RecordingSections,
	sink: ByteSink,
	signing?: { algorithm: SignatureAlgorithm; seed: Uint8Array },
): Promise<void> {
	const orderedSections: Array<{
		name: string;
		file: OpfsTempFile;
	}> = [{ name: "catalog", file: sections.catalog }];

	for (const track of sections.tracks) {
		orderedSections.push(
			{ name: `${track.name}:index`, file: track.index },
			{ name: `${track.name}:frames`, file: track.frames },
		);
	}

	const descriptors = new Map<string, SectionDescriptor>();
	let sectionOffset = 0;

	for (const section of orderedSections) {
		descriptors.set(section.name, {
			name: section.name,
			offset: sectionOffset,
			length: section.file.length,
		});
		sectionOffset += section.file.length;
	}

	const catalog = descriptors.get("catalog");
	if (!catalog) throw new Error("missing catalog section");

	const tracks = sections.tracks.map((track) => {
		const index = descriptors.get(`${track.name}:index`);
		const frames = descriptors.get(`${track.name}:frames`);

		if (!index || !frames) {
			throw new Error(`missing section for track ${track.name}`);
		}

		return { name: track.name, index, frames };
	});

	const metadata: Metadata = {
		container_version: CONTAINER_VERSION,
		catalog_format: "hang-catalog-frames",
		catalog,
		tracks,
	};

	try {
				const header = encodeContainerHeader(metadata);
		await sink.write(header);

		for (const section of orderedSections) {
			await section.file.copyTo(sink);
		}

		const headerHash = await hashBytes("header-metadata", 0, header);
		const hashes = [headerHash];

		let absoluteOffset = header.byteLength;
		for (const section of orderedSections) {
			await section.file.close();
			const file = await section.file.handle.getFile();
			const bytes = new Uint8Array(await file.arrayBuffer());
			hashes.push(await hashBytes(section.name, absoluteOffset, bytes));
			absoluteOffset += bytes.byteLength;
		}

		const root = await merkleRoot(hashes);
		const manifest: IntegrityManifest = {
			sections: hashes,
			merkle_root: Array.from(root, (byte) =>
				byte.toString(16).padStart(2, "0"),
			).join(""),
			...(signing
				? { signature: await signRoot(signing.algorithm, signing.seed, root) }
				: {}),
		};

		await sink.write(encodeContainerTrailer(manifest));
		await sink.close();

	} catch (error) {
		try {
			await sink.abort?.(error);
		} catch {
			// Preserve the original recording or output error.
		}
		throw error;
	}
}

async function captureToTempFiles(
	options: BrowserRecordOptions,
): Promise<RecordingSections> {
	const include = options.include ?? [];
	const exclude = options.exclude ?? [];
	const origin = new Moq.Origin.Producer();

	let connection:
		| Awaited<ReturnType<typeof Moq.Connection.connect>>
		| undefined;
	let request: any;
	let tempDirectory: OpfsTempDirectory | undefined;

	try {
		connection = await Moq.Connection.connect({
			url: new URL(options.relayUrl),
			consume: origin,
		});

		const broadcastRequest = origin.request(
			Moq.Path.from(options.broadcastName),
		);
		request = broadcastRequest;

		const broadcast = await broadcastRequest.broadcast();
		const catalogSubscriber = broadcast.track("catalog.json").subscribe();
		const catalogGroup = await catalogSubscriber.recvGroup();

		if (!catalogGroup) {
			throw new Error("catalog track ended without a catalog frame");
		}

		const firstCatalogFrame = await catalogGroup.readFrame();
		if (!firstCatalogFrame) {
			throw new Error("catalog track has no initial frame");
		}

		const catalogPayload = new Uint8Array(firstCatalogFrame.payload);
		let catalog: unknown;

		try {
			catalog = JSON.parse(new TextDecoder().decode(catalogPayload));
		} catch {
			throw new Error("catalog track contains invalid JSON");
		}

		const trackNames = catalogTrackNames(catalog).filter((name) =>
			selected(name, include, exclude),
		);

		tempDirectory = await OpfsTempDirectory.create();

		const catalogFile = await tempDirectory.createFile("catalog.frames");
		await writeSingleFrame(
			catalogFile,
			timestampMicros(firstCatalogFrame.timestamp),
			catalogPayload,
		);

		const tracks: RecordingTrack[] = [];
		const taskErrors: unknown[] = [];
		const tasks: Promise<void>[] = [];

		for (let trackIndex = 0; trackIndex < trackNames.length; trackIndex++) {
			const name = trackNames[trackIndex];
			if (name === undefined) continue;

			const framesFile = await tempDirectory.createFile(
				`track-${trackIndex}.frames`,
			);
			const indexFile = await tempDirectory.createFile(
				`track-${trackIndex}.index`,
			);
			tracks.push({ name, index: indexFile, frames: framesFile });

			const task = (async () => {
				const track = broadcast.track(name);
				let offset = 0;

				try {
					for await (const group of readTrack(track, options.signal)) {
						for (let i = 0; i < group.frames.length; i++) {
							const frame = group.frames[i];
							if (!frame) continue;

							const encoded = encodeFrame(frame.timestamp, frame.payload);
							const indexEntry = encodeIndexEntry({
								timestamp: frame.timestamp,
								offset,
								encodedLength: encoded.byteLength,
								groupEnd: i === group.frames.length - 1,
							});

							await indexFile.write(indexEntry);
							await framesFile.write(encoded);
							offset += encoded.byteLength;
						}
					}
				} catch (error) {
					taskErrors.push(
						new Error(`recording track ${name} failed`, { cause: error }),
					);
				} finally {
					await framesFile.close();
					await indexFile.close();
				}
			})();

			tasks.push(task);
		}

		await waitForAbort(options.signal);

		// Let each reader finish its current group before closing the request.
		await Promise.all(tasks);
		broadcastRequest.close();

		if (taskErrors.length > 0) {
			throw new AggregateError(
				taskErrors,
				"one or more recording tracks failed",
			);
		}

		return { catalog: catalogFile, tracks, tempDirectory };
	} catch (error) {
		if (tempDirectory) {
			try {
				await tempDirectory.remove();
			} catch {
				// Preserve the original recording error.
			}
		}
		throw error;
	} finally {
		try {
			request?.close();
		} catch {
			// Ignore errors while closing an already-closed request.
		}

		try {
			await connection?.close();
		} finally {
			origin.close();
		}
	}
}

export async function recordToFile(
	options: BrowserRecordFileOptions,
): Promise<void> {
	const sections = await captureToTempFiles(options);

	try {
		const sink = await FileSink.create(options.fileHandle);
		const seed = await getSigningSeed(options);
const signing =
	options.algorithm && seed
		? { algorithm: options.algorithm, seed }
		: undefined;

await finalizeContainer(sections, sink, signing);
	} finally {
		await sections.tempDirectory.remove();
	}
}

export async function recordToBlob(
	options: BrowserRecordOptions,
): Promise<Blob> {
	const sections = await captureToTempFiles(options);

	try {
		const sink = new BlobSink();
		const seed = await getSigningSeed(options);
const signing =
	options.algorithm && seed
		? { algorithm: options.algorithm, seed }
		: undefined;

await finalizeContainer(sections, sink, signing);
		return sink.toBlob();
	} finally {
		await sections.tempDirectory.remove();
	}
}
