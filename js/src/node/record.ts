import * as Moq from "@moq/net";
import { mkdir, mkdtemp, open, readFile, rm, stat } from "node:fs/promises";
import path from "node:path";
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
	type IntegrityManifest,
} from "../core/integrity.js";
import { catalogTrackNames, safeComponent, selected } from "../core/tracks.js";
import { NodeFileSink } from "./io.js";
import { readTrack, timestampMicros } from "./moq.js";

export type RecordOptions = {
	relayUrl: string;
	broadcastName: string;
	output: string;
	include?: string[];
	exclude?: string[];
	signal: AbortSignal;
};

type RecordingTrack = {
	name: string;
	indexPath: string;
	framesPath: string;
};

async function writeSingleFrame(
	filePath: string,
	timestamp: number,
	payload: Uint8Array,
): Promise<void> {
	const sink = await NodeFileSink.create(filePath);

	try {
		await sink.write(encodeFrame(timestamp, payload));
		await sink.close();
	} catch (error) {
		await sink.abort();
		throw error;
	}
}

async function copyFileIntoSink(
	filePath: string,
	sink: NodeFileSink,
): Promise<number> {
	const file = await open(filePath, "r");
	const buffer = new Uint8Array(1024 * 1024);
	let position = 0;

	try {
		for (;;) {
			const { bytesRead } = await file.read(
				buffer,
				0,
				buffer.byteLength,
				position,
			);

			if (bytesRead === 0) return position;

			await sink.write(buffer.subarray(0, bytesRead));
			position += bytesRead;
		}
	} finally {
		await file.close();
	}
}

async function finalizeContainer(
	outputPath: string,
	catalogPath: string,
	tracks: RecordingTrack[],
): Promise<void> {
	const sections: Array<{ name: string; path: string }> = [
		{ name: "catalog", path: catalogPath },
	];

	for (const track of tracks) {
		sections.push(
			{ name: `${track.name}:index`, path: track.indexPath },
			{ name: `${track.name}:frames`, path: track.framesPath },
		);
	}

	const descriptors = new Map<string, SectionDescriptor>();
	let sectionOffset = 0;

	for (const section of sections) {
		const sectionStat = await stat(section.path);
		descriptors.set(section.name, {
			name: section.name,
			offset: sectionOffset,
			length: sectionStat.size,
		});
		sectionOffset += sectionStat.size;
	}

	const catalog = descriptors.get("catalog");
	if (!catalog) throw new Error("missing catalog section");

	const trackMetadata = tracks.map((track) => {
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
		tracks: trackMetadata,
	};

	await mkdir(path.dirname(path.resolve(outputPath)), { recursive: true });
	const sink = await NodeFileSink.create(outputPath);

	try {
		const header = encodeContainerHeader(metadata);
		await sink.write(header);

		for (const section of sections) {
			await copyFileIntoSink(section.path, sink);
		}

		// Hash the same header and ordered section bytes that were written.
		const hashes = [await hashBytes("header-metadata", 0, header)];
		let absoluteOffset = header.byteLength;

		for (const section of sections) {
			const bytes = new Uint8Array(await readFile(section.path));
			hashes.push(await hashBytes(section.name, absoluteOffset, bytes));
			absoluteOffset += bytes.byteLength;
		}

		const root = await merkleRoot(hashes);
		const manifest: IntegrityManifest = {
			sections: hashes,
			merkle_root: Array.from(root, (byte) =>
				byte.toString(16).padStart(2, "0"),
			).join(""),
		};

		await sink.write(encodeContainerTrailer(manifest));
		await sink.close();
	} catch (error) {
		await sink.abort();
		throw error;
	}
}

function waitForAbort(signal: AbortSignal): Promise<void> {
	if (signal.aborted) return Promise.resolve();

	return new Promise((resolve) => {
		signal.addEventListener("abort", () => resolve(), { once: true });
	});
}

export async function record(options: RecordOptions): Promise<void> {
	const include = options.include ?? [];
	const exclude = options.exclude ?? [];
	const url = new URL(options.relayUrl);
	const origin = new Moq.Origin.Producer();

	let connection:
		| Awaited<ReturnType<typeof Moq.Connection.connect>>
		| undefined;
	let request: any;
	let tempDir: string | undefined;

	try {
		connection = await Moq.Connection.connect({ url, consume: origin });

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

		const outputDirectory = path.dirname(path.resolve(options.output));
		await mkdir(outputDirectory, { recursive: true });
		tempDir = await mkdtemp(
			path.join(
				outputDirectory,
				`.${safeComponent(options.broadcastName)}.recording-`,
			),
		);

		const catalogPath = path.join(tempDir, "catalog.frames");
		await writeSingleFrame(
			catalogPath,
			timestampMicros(firstCatalogFrame.timestamp),
			catalogPayload,
		);

		const trackFiles: RecordingTrack[] = [];
		const taskErrors: unknown[] = [];
		const tasks: Promise<void>[] = [];

		for (const name of trackNames) {
			const track = broadcast.track(name);
			const safeName = safeComponent(name);
			const framesPath = path.join(tempDir, `${safeName}.frames`);
			const indexPath = path.join(tempDir, `${safeName}.index`);
			trackFiles.push({ name, framesPath, indexPath });

			const task = (async () => {
				const framesFile = await open(framesPath, "w");
				const indexFile = await open(indexPath, "w");
				let offset = 0;

				try {
					for await (const group of readTrack(
						name,
						track,
						options.signal,
					)) {
						for (let i = 0; i < group.frames.length; i++) {
							const frame = group.frames[i];
							const encoded = encodeFrame(
								frame.timestamp,
								frame.payload,
							);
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
				} finally {
					await framesFile.close();
					await indexFile.close();
				}
			})();

			tasks.push(
				task.catch((error: unknown) => {
					taskErrors.push(
						new Error(`recording track ${name} failed`, { cause: error }),
					);
				}),
			);
		}

		console.log("Recording. Abort the supplied signal to stop.");
		await waitForAbort(options.signal);

		// Wait for readers to finish any group they already received.
		await Promise.all(tasks);
		broadcastRequest.close();

		if (taskErrors.length > 0) {
			throw new AggregateError(
				taskErrors,
				"one or more recording tracks failed",
			);
		}

		await finalizeContainer(options.output, catalogPath, trackFiles);
		console.log(`Saved recording: ${options.output}`);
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

		if (tempDir) {
			await rm(tempDir, { recursive: true, force: true });
		}
	}
}
