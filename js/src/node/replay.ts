import * as Moq from "@moq/net";
import path from "node:path";
import { formatDuration, selected } from "../core/tracks.js";
import { NodeFileReader } from "./io.js";
import {
	readContainer,
	loadEntries,
	readFramePayload,
	type ReplayOptions as ContainerReplayOptions,
} from "../core/container.js";
import { timestampFromMicros } from "./moq.js";

export type ReplayOptions = {
	relayUrl: string;
	file: string;
	broadcastName?: string;
	include?: string[];
	exclude?: string[];
	verify?: boolean;
	publicKey?: ContainerReplayOptions["publicKey"];
};

export async function replay(options: ReplayOptions): Promise<void> {
	const reader = await NodeFileReader.open(options.file);
	let connection: Awaited<ReturnType<typeof Moq.Connection.connect>> | undefined;
	const origin = new Moq.Origin.Producer();
	let route: any;

	try {
		const container = await readContainer(reader, {
			verify: options.verify,
			publicKey: options.publicKey,
		});

		const routeName =
			options.broadcastName ??
			path.basename(options.file).replace(/\.[^.]+$/, "") ??
			"replay";

		connection = await Moq.Connection.connect({
			url: new URL(options.relayUrl),
			publish: origin.consume(),
		});

		route = origin.route(Moq.Path.from(routeName));
		const broadcast = route.broadcast;

		const catalogEntries = await loadEntries(
			reader,
			container.dataOffset,
			container.metadata.catalog,
		);
		const firstCatalog = catalogEntries[0];
		if (!firstCatalog) throw new Error("recording has no initial catalog");

		const catalogPayload = await readFramePayload(
			reader,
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

		const prepared: Array<{
			track: (typeof container.metadata.tracks)[number];
			entries: Awaited<ReturnType<typeof loadEntries>>;
		}> = [];
		let totalDuration = 0;

		for (const track of container.metadata.tracks) {
			if (!selected(track.name, options.include, options.exclude)) continue;

			const entries = await loadEntries(
				reader,
				container.dataOffset,
				track.frames,
				track.index,
			);

			if (entries.length > 1) {
				totalDuration = Math.max(
					totalDuration,
					entries.at(-1)!.timestamp - entries[0]!.timestamp,
				);
			}

			prepared.push({ track, entries });
		}

		const start = Date.now();

		const tasks = prepared.map(async ({ track: metadata, entries }) => {
			const output = broadcast.createTrack(metadata.name, {
				timescale: Moq.Time.Timescale.MICRO,
			});
			if (!output) {
				throw new Error(`could not create track ${metadata.name}`);
			}

			let group: any;

			for (const entry of entries) {
				const payload = await readFramePayload(
					reader,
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
				if (wait > 0) {
					await new Promise<void>((resolve) => setTimeout(resolve, wait));
				}
			}

			if (group) {
				throw new Error(`track ${metadata.name} ended before group boundary`);
			}
		});

		const results = await Promise.allSettled(tasks);
		const errors = results
			.filter(
				(result): result is PromiseRejectedResult =>
					result.status === "rejected",
			)
			.map((result) => result.reason);

		if (errors.length > 0) {
			throw new AggregateError(errors, "one or more replay tracks failed");
		}

		console.log(`Replay complete (${formatDuration(totalDuration / 1000)}).`);
	} finally {
		try {
			route?.broadcast?.close();
		} finally {
			try {
				await connection?.close();
			} finally {
				origin.close();
				await reader.close();
			}
		}
	}
}

