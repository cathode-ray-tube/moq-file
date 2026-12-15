import type { ByteSink, RandomAccessReader } from "../core/io.js";

export class BlobReader implements RandomAccessReader {
	constructor(private readonly blob: Blob) {}

	async size(): Promise<number> {
		return this.blob.size;
	}

	async read(offset: number, length: number): Promise<Uint8Array> {
		if (
			!Number.isSafeInteger(offset) ||
			!Number.isSafeInteger(length) ||
			offset < 0 ||
			length < 0 ||
			offset + length > this.blob.size
		) {
			throw new RangeError(
				`read outside available data: offset=${offset}, length=${length}, size=${this.blob.size}`,
			);
		}

		return new Uint8Array(
			await this.blob.slice(offset, offset + length).arrayBuffer(),
		);
	}
}

export class BlobSink implements ByteSink {
	private readonly chunks: BlobPart[] = [];
	private closed = false;

	async write(bytes: Uint8Array): Promise<void> {
		if (this.closed) throw new Error("sink is closed");
		// Copy so later reuse of the supplied array cannot mutate the output.
		this.chunks.push(bytes.slice());
	}

	async close(): Promise<void> {
		this.closed = true;
	}

	async abort(): Promise<void> {
		this.closed = true;
		this.chunks.length = 0;
	}

	toBlob(type = "application/octet-stream"): Blob {
		if (!this.closed) throw new Error("close the sink before creating a Blob");
		return new Blob(this.chunks, { type });
	}
}
