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
import { catalogTrackNames, selected } from "../core/tracks.js";
import {
	BlobSink,
	FileSink,
	OpfsTempDirectory,
	type OpfsTempFile,
} from "./io.js";
import { readTrack, timestampMicros } from "./moq.js";

type BrowserRecordOptions = {
	relayUrl: string;
	broadcastName: string;
	include?: string[];
	exclude?: string[];
	signal: AbortSignal;
};

export type BrowserRecordBlobOptions = BrowserRecordOptions;

export type BrowserRecordFileOptions = BrowserRecordOptions & {
	fileHandle: FileSystemFileHandle;
};

export type BrowserRecordOptionsWithFile = BrowserRecordFileOptions;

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
		container_version: 2,
		catalog_format: "hang-catalog-frames",
		catalog,
		tracks,
	};

	try {
		await sink.write(encodeContainerHeader(metadata));

		for (const section of orderedSections) {
			await section.file.copyTo(sink);
		}

		await sink.write(encodeContainerTrailer());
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
							if (options.signal.aborted) return;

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
		broadcastRequest.close();
		await Promise.all(tasks);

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
		await finalizeContainer(sections, sink);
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
		await finalizeContainer(sections, sink);
		return sink.toBlob();
	} finally {
		await sections.tempDirectory.remove();
	}
}
