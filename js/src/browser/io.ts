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
			offset > this.blob.size ||
			length > this.blob.size - offset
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

export class FileSink implements ByteSink {
	private closed = false;

	constructor(
		private readonly writable: FileSystemWritableFileStream,
	) {}

	static async create(handle: FileSystemFileHandle): Promise<FileSink> {
		return new FileSink(await handle.createWritable());
	}

	async write(bytes: Uint8Array): Promise<void> {
		if (this.closed) throw new Error("sink is closed");
		await this.writable.write(Uint8Array.from(bytes));
	}

	async close(): Promise<void> {
		if (this.closed) return;
		await this.writable.close();
		this.closed = true;
	}

	async abort(reason?: unknown): Promise<void> {
		if (this.closed) return;
		this.closed = true;
		await this.writable.abort(reason);
	}
}

export class OpfsTempFile {
	private writable: FileSystemWritableFileStream | undefined;
	private currentLength = 0;

	constructor(
		readonly handle: FileSystemFileHandle,
		writable: FileSystemWritableFileStream,
	) {
		this.writable = writable;
	}

	get length(): number {
		return this.currentLength;
	}

	async write(bytes: Uint8Array): Promise<void> {
		if (!this.writable) throw new Error("temporary file is closed");
		await this.writable.write(Uint8Array.from(bytes));
		this.currentLength += bytes.byteLength;
	}

	async close(): Promise<void> {
		if (!this.writable) return;
		const writable = this.writable;
		this.writable = undefined;
		await writable.close();
	}

	async copyTo(sink: ByteSink): Promise<void> {
		await this.close();

		const file = await this.handle.getFile();
		const reader = file.stream().getReader();

		try {
			for (;;) {
				const { done, value } = await reader.read();
				if (done) return;
				if (value) await sink.write(value);
			}
		} finally {
			reader.releaseLock();
		}
	}
}

export class OpfsTempDirectory {
	private constructor(
		private readonly root: FileSystemDirectoryHandle,
		private readonly name: string,
		private readonly directory: FileSystemDirectoryHandle,
	) {}

	static async create(): Promise<OpfsTempDirectory> {
		if (!navigator.storage?.getDirectory) {
			throw new Error("the Origin Private File System is unavailable");
		}

		const root = await navigator.storage.getDirectory();
		const name = `recording-${crypto.randomUUID()}`;
		const directory = await root.getDirectoryHandle(name, { create: true });

		return new OpfsTempDirectory(root, name, directory);
	}

	async createFile(name: string): Promise<OpfsTempFile> {
		const handle = await this.directory.getFileHandle(name, { create: true });
		const writable = await handle.createWritable();
		return new OpfsTempFile(handle, writable);
	}

	async remove(): Promise<void> {
		await this.root.removeEntry(this.name, { recursive: true });
	}
}
