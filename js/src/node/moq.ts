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
		if (signal?.aborted) return;

		let group: any;

		try {
			if (!signal) {
				group = await subscriber.recvGroup();
			} else {
				const result = await new Promise<
					{ type: "group"; group: any } | { type: "abort" }
				>((resolve, reject) => {
					const cleanup = () => {
						signal.removeEventListener("abort", onAbort);
					};

					const onAbort = () => {
						cleanup();
						resolve({ type: "abort" });
					};

					signal.addEventListener("abort", onAbort, { once: true });

					subscriber.recvGroup().then(
						(receivedGroup: any) => {
							cleanup();
							resolve({ type: "group", group: receivedGroup });
						},
						(error: unknown) => {
							cleanup();
							reject(error);
						},
					);

					// Cover aborts that happen just before the listener is added.
					if (signal.aborted) onAbort();
				});

				if (result.type === "abort") return;
				group = result.group;
			}
		} catch (error) {
			if (signal?.aborted) return;
			throw error;
		}

		if (!group) return;

		const frames: MoqFrame[] = [];

		// Once a group has arrived, drain it fully. Abort only stops the
		// reader from requesting a subsequent group.
		for (;;) {
			let frame: any;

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
