import * as Moq from "@moq/net";
import {
	encodeContainerHeader,
	encodeContainerTrailer,
	encodeFrame,
	encodeIndexEntry,
	type Metadata,
	type SectionDescriptor,
} from "../core/container.js";
import { catalogTrackNames, selected } from "../core/tracks.js";
import { BlobSink } from "./io.js";
import { readTrack, timestampMicros } from "./moq.js";

export type BrowserRecordOptions = {
	relayUrl: string;
	broadcastName: string;
	include?: string[];
	exclude?: string[];
	signal: AbortSignal;
};

type Section = {
	name: string;
	chunks: Uint8Array[];
	length: number;
};

function makeSection(name: string): Section {
	return { name, chunks: [], length: 0 };
}

function append(section: Section, bytes: Uint8Array): void {
	section.chunks.push(bytes);
	section.length += bytes.byteLength;
}

function sectionBytes(section: Section): Uint8Array[] {
	return section.chunks;
}

function waitForAbort(signal: AbortSignal): Promise<void> {
	if (signal.aborted) return Promise.resolve();

	return new Promise((resolve) => {
		signal.addEventListener("abort", () => resolve(), { once: true });
	});
}

export async function recordToBlob(
	options: BrowserRecordOptions,
): Promise<Blob> {
	const include = options.include ?? [];
	const exclude = options.exclude ?? [];
	const origin = new Moq.Origin.Producer();
	let connection: Awaited<ReturnType<typeof Moq.Connection.connect>> | undefined;
	let request: any;

	try {
		connection = await Moq.Connection.connect({
			url: new URL(options.relayUrl),
			consume: origin,
		});

		const broadcastRequest = origin.request(Moq.Path.from(options.broadcastName));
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

		const names = catalogTrackNames(catalog).filter((name) =>
			selected(name, include, exclude),
		);

		const catalogSection = makeSection("catalog");
		append(
			catalogSection,
			encodeFrame(timestampMicros(firstCatalogFrame.timestamp), catalogPayload),
		);

		const trackSections = names.map((name) => ({
			name,
			index: makeSection(`${name}:index`),
			frames: makeSection(`${name}:frames`),
		}));

		const taskErrors: unknown[] = [];
		const tasks = trackSections.map(async ({ name, index, frames }) => {
			const track = broadcast.track(name);
			let offset = 0;

			try {
				for await (const group of readTrack(track, options.signal)) {
					for (let i = 0; i < group.frames.length; i++) {
						if (options.signal.aborted) return;

						const frame = group.frames[i];
						const encoded = encodeFrame(frame.timestamp, frame.payload);

						append(
							index,
							encodeIndexEntry({
								timestamp: frame.timestamp,
								offset,
								encodedLength: encoded.byteLength,
								groupEnd: i === group.frames.length - 1,
							}),
						);
						append(frames, encoded);
						offset += encoded.byteLength;
					}
				}
			} catch (error) {
				taskErrors.push(
					new Error(`recording track ${name} failed`, { cause: error }),
				);
			}
		});

		await waitForAbort(options.signal);
		broadcastRequest.close();
		await Promise.all(tasks);

		if (taskErrors.length > 0) {
			throw new AggregateError(taskErrors, "one or more recording tracks failed");
		}

		const sections = [
			catalogSection,
			...trackSections.flatMap(({ index, frames }) => [index, frames]),
		];

		let offset = 0;
		const descriptors = new Map<string, SectionDescriptor>();

		for (const section of sections) {
			descriptors.set(section.name, {
				name: section.name,
				offset,
				length: section.length,
			});
			offset += section.length;
		}

		const catalogDescriptor = descriptors.get("catalog");
		if (!catalogDescriptor) throw new Error("missing catalog section");

		const tracks = trackSections.map(({ name }) => {
			const index = descriptors.get(`${name}:index`);
			const frames = descriptors.get(`${name}:frames`);
			if (!index || !frames) {
				throw new Error(`missing section for track ${name}`);
			}
			return { name, index, frames };
		});

		const metadata: Metadata = {
			container_version: 2,
			catalog_format: "hang-catalog-frames",
			catalog: catalogDescriptor,
			tracks,
		};

		const sink = new BlobSink();

		try {
			await sink.write(encodeContainerHeader(metadata));
			for (const section of sections) {
				for (const chunk of sectionBytes(section)) {
					await sink.write(chunk);
				}
			}
			await sink.write(encodeContainerTrailer());
			await sink.close();
			return sink.toBlob();
		} catch (error) {
			await sink.abort?.(error);
			throw error;
		}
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
