import * as Moq from "@moq/net";

export type MoqFrame = {
	timestamp: number;
	payload: Uint8Array;
};

export function timestampMicros(timestamp: Moq.Time.Timestamp): number {
	const value = Number(timestamp.asMicros());
	if (!Number.isSafeInteger(value) || value < 0) {
		throw new Error("timestamp is outside JavaScript's safe integer range");
	}
	return value;
}

export function timestampFromMicros(micros: number): Moq.Time.Timestamp {
	return new Moq.Time.Timestamp(micros, Moq.Time.Timescale.MICRO);
}

export async function* readTrack(trackName: string, track: any): AsyncGenerator<{
	frames: MoqFrame[];
}> {
	console.log(`Recording track: ${trackName}`);
	const subscriber = track.subscribe();

	for (;;) {
		const group = await subscriber.recvGroup();
		if (!group) return;

		const frames: MoqFrame[] = [];
		for (;;) {
			let frame: Moq.Group.Frame | undefined;
			try {
				frame = await group.readFrame();
			} catch (error) {
				if (error instanceof Moq.Errors.Stream) break;
				throw error;
			}
			if (!frame) break;
			frames.push({
				timestamp: timestampMicros(frame.timestamp),
				payload: frame.payload,
			});
		}
		if (frames.length) yield { frames };
	}
}

export async function publishFrame(
	track: Moq.Track.Producer,
	payload: Uint8Array,
	timestamp: number,
): Promise<void> {
	const frameTimestamp = timestampFromMicros(timestamp);
	const group = track.appendGroup({
		payload,
		timestamp: frameTimestamp,
	});
	group.finish();
}
