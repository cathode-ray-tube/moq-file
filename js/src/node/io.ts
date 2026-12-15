import { open, type FileHandle } from "node:fs/promises";
import type { ByteSink, RandomAccessReader } from "../core/io.js";

export class NodeFileReader implements RandomAccessReader {
	private constructor(
		private readonly file: FileHandle,
		private readonly fileSize: number,
	) {}

	static async open(path: string): Promise<NodeFileReader> {
		const file = await open(path, "r");

		try {
			const stats = await file.stat();
			return new NodeFileReader(file, stats.size);
		} catch (error) {
			await file.close();
			throw error;
		}
	}

	async size(): Promise<number> {
		return this.fileSize;
	}

	async read(offset: number, length: number): Promise<Uint8Array> {
		if (
			!Number.isSafeInteger(offset) ||
			!Number.isSafeInteger(length) ||
			offset < 0 ||
			length < 0 ||
			offset + length > this.fileSize
		) {
			throw new RangeError(
				`read outside available data: offset=${offset}, length=${length}, size=${this.fileSize}`,
			);
		}

		const bytes = new Uint8Array(length);
		let bytesRead = 0;

		while (bytesRead < length) {
			const result = await this.file.read(
				bytes,
				bytesRead,
				length - bytesRead,
				offset + bytesRead,
			);

			if (result.bytesRead === 0) {
				throw new Error("unexpected end of file");
			}

			bytesRead += result.bytesRead;
		}

		return bytes;
	}

	async close(): Promise<void> {
		await this.file.close();
	}
}

export class NodeFileSink implements ByteSink {
	private closed = false;

	private constructor(
		private readonly file: FileHandle,
	) {}

	static async create(path: string): Promise<NodeFileSink> {
		const file = await open(path, "w");
		return new NodeFileSink(file);
	}

	async write(bytes: Uint8Array): Promise<void> {
		if (this.closed) throw new Error("sink is closed");

		let bytesWritten = 0;
		while (bytesWritten < bytes.byteLength) {
			const result = await this.file.write(
				bytes,
				bytesWritten,
				bytes.byteLength - bytesWritten,
				null,
			);

			if (result.bytesWritten === 0) {
				throw new Error("failed to write file data");
			}

			bytesWritten += result.bytesWritten;
		}
	}

	async close(): Promise<void> {
		if (this.closed) return;
		this.closed = true;
		await this.file.close();
	}

	async abort(): Promise<void> {
		if (this.closed) return;
		this.closed = true;
		await this.file.close();
	}
}
