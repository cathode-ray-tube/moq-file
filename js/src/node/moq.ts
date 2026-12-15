import * as Moq from "@moq/net";

export type MoqFrame = {
	timestamp: number;
	payload: Uint8Array;
};

export function timestampMicros(timestamp: Moq.Time.Timestamp): number {
	const value = Number(timestamp.asMicros());

	if (!Number.isSafeInteger(value) || value < 0) {
		throw new RangeError("timestamp is outside JavaScript's safe integer range");
	}

	return value;
}

export function timestampFromMicros(micros: number): Moq.Time.Timestamp {
	if (!Number.isSafeInteger(micros) || micros < 0) {
		throw new RangeError(`invalid timestamp: ${micros}`);
	}

	return new Moq.Time.Timestamp(micros, Moq.Time.Timescale.MICRO);
}

export async function* readTrack(
	trackName: string,
	track: any,
	signal?: AbortSignal,
): AsyncGenerator<{ frames: MoqFrame[] }> {
	const subscriber = track.subscribe();

	for (;;) {
		let group: any;

		try {
			group = await subscriber.recvGroup();
		} catch (error) {
			if (signal?.aborted) return;
			throw error;
		}

		if (!group) return;

		const frames: MoqFrame[] = [];

		for (;;) {
			let frame: any;

			try {
				frame = await group.readFrame();
			} catch (error) {
				if (signal?.aborted) return;
				if (error instanceof Moq.Errors.Stream) break;
				throw error;
			}

			if (!frame) break;

			frames.push({
				timestamp: timestampMicros(frame.timestamp),
				payload: frame.payload,
			});
		}

		if (frames.length > 0) yield { frames };
	}
}

export async function publishFrame(
	track: Moq.Track.Producer,
	payload: Uint8Array,
	timestamp: number,
): Promise<void> {
	const group = track.appendGroup({
		payload,
		timestamp: timestampFromMicros(timestamp),
	});
	group.finish();
}
