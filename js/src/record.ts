import * as Moq from "@moq/net";
import { mkdir, open } from "node:fs/promises";
import path from "node:path";
import {
	encodeFrame,
	encodeIndexEntry,
	finalizeContainer,
	writeSingleFrame,
	type RecordingTrackInput,
} from "./container.js";
import { readTrack, timestampMicros } from "./moq.js";
import { catalogTrackNames, safeComponent, selected } from "./tracks.js";

type RecordOptions = {
	relayUrl: string;
	broadcastName: string;
	output: string;
	include: string[];
	exclude: string[];
};

export async function record(options: RecordOptions): Promise<void> {
	const url = new URL(options.relayUrl);
	const origin = new Moq.Origin.Producer();
	const connection = await Moq.Connection.connect({
		url,
		consume: origin,
	});

	const request = origin.request(Moq.Path.from(options.broadcastName));
	const broadcast = await request.broadcast();

	const catalogSubscriber = broadcast.track("catalog.json").subscribe();
	const catalogGroup = await catalogSubscriber.recvGroup();
	if (!catalogGroup) throw new Error("catalog track ended without a catalog frame");

	const firstCatalogFrame = await catalogGroup.readFrame();
	if (!firstCatalogFrame) throw new Error("catalog track has no initial frame");

	const catalogPayload = Buffer.from(firstCatalogFrame.payload);
	const catalog = JSON.parse(catalogPayload.toString("utf8"));
	const names = catalogTrackNames(catalog).filter((name) =>
		selected(name, options.include, options.exclude),
	);

	const parent = path.dirname(options.output);
	const tempDir = path.join(parent, `.${safeComponent(options.broadcastName)}.recording`);
	await mkdir(tempDir, { recursive: true });

	const catalogPath = path.join(tempDir, "catalog.frames");
	await writeSingleFrame(catalogPath, timestampMicros(firstCatalogFrame.timestamp), catalogPayload);

	const stop = new AbortController();
	process.once("SIGINT", () => stop.abort());

	const trackFiles: RecordingTrackInput[] = [];
	const tasks: Promise<void>[] = [];

	for (const name of names) {
		const track = broadcast.track(name);
		const safeName = safeComponent(name);
		const framesPath = path.join(tempDir, `${safeName}.frames`);
		const indexPath = path.join(tempDir, `${safeName}.index`);
		trackFiles.push({ name, framesPath, indexPath });

		tasks.push((async () => {
			const framesFile = await open(framesPath, "w");
			const indexFile = await open(indexPath, "w");
			let offset = 0;

			try {
				for await (const group of readTrack(name, track)) {
					for (let i = 0; i < group.frames.length; i++) {
						if (stop.signal.aborted) return;

						const frame = group.frames[i];
						const encoded = encodeFrame(frame.timestamp, frame.payload);
						await indexFile.write(
							encodeIndexEntry({
								timestamp: frame.timestamp,
								offset,
								encodedLength: encoded.length,
								groupEnd: i === group.frames.length - 1,
							}),
						);
						await framesFile.write(encoded);
						offset += encoded.length;
					}
				}
			} finally {
				await framesFile.close();
				await indexFile.close();
			}
		})());
	}

	console.log("Recording. Press Ctrl-C to stop.");
	await new Promise<void>((resolve) => {
		if (stop.signal.aborted) return resolve();
		stop.signal.addEventListener("abort", () => resolve(), { once: true });
	});

	// Track readers may remain blocked waiting for another group after the stop signal.
	// Closing the request tears down their subscription streams.
	request.close();
	await Promise.allSettled(tasks);

	await finalizeContainer(options.output, catalogPath, trackFiles);
	console.log(`Saved recording: ${options.output}`);

	await connection.close();
	origin.close();
}
