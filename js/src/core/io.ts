/**
 * Random-access input used by the container reader.
 *
 * Node adapters can implement this with a file handle. Browser adapters can
 * implement it with Blob.slice().arrayBuffer().
 */
export interface RandomAccessReader {
	size(): Promise<number>;
	read(offset: number, length: number): Promise<Uint8Array>;
}

/**
 * Sequential output used by container writers and platform adapters.
 */
export interface ByteSink {
	write(bytes: Uint8Array): Promise<void>;
	close(): Promise<void>;
	abort?(reason?: unknown): Promise<void>;
}

/**
 * A reader over in-memory bytes. Useful for tests and browser Blobs once read
 * into memory; large Blobs should use a slice-backed reader instead.
 */
export class Uint8ArrayReader implements RandomAccessReader {
	constructor(private readonly bytes: Uint8Array) {}

	async size(): Promise<number> {
		return this.bytes.byteLength;
	}

	async read(offset: number, length: number): Promise<Uint8Array> {
		checkRange(offset, length, this.bytes.byteLength);
		return this.bytes.slice(offset, offset + length);
	}
}

export function checkRange(
	offset: number,
	length: number,
	size: number,
): void {
	if (
		!Number.isSafeInteger(offset) ||
		!Number.isSafeInteger(length) ||
		offset < 0 ||
		length < 0 ||
		offset + length > size
	) {
		throw new RangeError(
			`read outside available data: offset=${offset}, length=${length}, size=${size}`,
		);
	}
}
