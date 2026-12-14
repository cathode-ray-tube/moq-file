import * as Moq from "@moq/net";
import { readContainer, loadEntries, readFramePayload } from "./container.js";
import { timestampFromMicros } from "./moq.js";
import { formatDuration, selected } from "./tracks.js";

type ReplayOptions = {
	relayUrl: string;
	file: string;
	broadcastName?: string;
	include: string[];
	exclude: string[];
};

export async function replay(options: ReplayOptions): Promise<void> {
	const container = await readContainer(options.file);
	const routeName =
		options.broadcastName ??
		options.file.split(/[\\/]/).pop()?.replace(/\.[^.]+$/, "") ??
		"replay";

	const origin = new Moq.Origin.Producer();
	const connection = await Moq.Connection.connect({
		url: new URL(options.relayUrl),
		publish: origin.consume(),
	});

	const route = origin.route(Moq.Path.from(routeName));
	const broadcast = route.broadcast;

	const catalogEntries = await loadEntries(
		options.file,
		container.dataOffset,
		container.metadata.catalog,
	);
	const firstCatalog = catalogEntries[0];
	if (!firstCatalog) throw new Error("recording has no initial catalog");

	const catalogPayload = await readFramePayload(
		options.file,
		container.dataOffset,
		container.metadata.catalog,
		firstCatalog,
	);

	const catalogTrack = broadcast.createTrack("catalog.json", {
		timescale: Moq.Time.Timescale.MICRO,
	});
	if (!catalogTrack) throw new Error("catalog track already exists");

	const catalogGroup = catalogTrack.appendGroup({
		payload: catalogPayload,
		timestamp: timestampFromMicros(firstCatalog.timestamp),
	});
	catalogGroup.finish();

	const prepared = [];
	let totalDuration = 0;

	for (const track of container.metadata.tracks) {
		if (!selected(track.name, options.include, options.exclude)) continue;

		const entries = await loadEntries(
			options.file,
			container.dataOffset,
			track.frames,
			track.index,
		);
		if (entries.length > 1) {
			totalDuration = Math.max(
				totalDuration,
				entries.at(-1)!.timestamp - entries[0].timestamp,
			);
		}
		prepared.push({ track, entries });
	}

	const start = Date.now();
	const tasks = prepared.map(async ({ track: metadata, entries }) => {
		const output = broadcast.createTrack(metadata.name, {
			timescale: Moq.Time.Timescale.MICRO,
		});
		if (!output) throw new Error(`could not create track ${metadata.name}`);

		let group: any;
		for (const entry of entries) {
			const payload = await readFramePayload(
				options.file,
				container.dataOffset,
				metadata.frames,
				entry,
			);
			if (!group) {
				group = output.appendGroup({
					payload,
					timestamp: timestampFromMicros(entry.timestamp),
				});
			} else {
				group.writeFrame({
					payload,
					timestamp: timestampFromMicros(entry.timestamp),
				});
			}

			if (entry.groupEnd) {
				group.finish();
				group = undefined;
			}

			const elapsed = entry.timestamp - (entries[0]?.timestamp ?? 0);
			const wait = start + Math.floor(elapsed / 1000) - Date.now();
			if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
		}

		if (group) throw new Error(`track ${metadata.name} ended before group boundary`);
	});

	await Promise.all(tasks);
	console.log(`Replay complete (${formatDuration(totalDuration / 1000)}).`);

	route.broadcast.close();
	await connection.close();
	origin.close();
}
