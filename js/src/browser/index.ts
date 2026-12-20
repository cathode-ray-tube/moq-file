export {
	CONTAINER_VERSION,
	INTEGRITY_MAGIC,
	INTEGRITY_DOMAIN,
	LEAF_DOMAIN,
	NODE_DOMAIN,
	hashBytes,
	hashRange,
	merkleRoot,
	signRoot,
	verifySignature,
	type IntegrityManifest,
	type SectionHash,
	type SignatureAlgorithm,
	type SignatureManifest,
} from "../core/integrity.js";

export {
	readContainer,
	loadEntries,
	readFramePayload,
	encodeContainerHeader,
	encodeContainerTrailer,
	encodeFrame,
	encodeIndexEntry,
	encodeU32,
	encodeU64,
	decodeU32,
	decodeU64,
} from "../core/container.js";

export {
	formatDuration,
	safeComponent,
	selected,
	catalogTrackNames,
} from "../core/tracks.js";

export {
	BlobReader,
	BlobSink,
	FileSink,
	OpfsTempDirectory,
	OpfsTempFile,
} from "./io.js";

export {
	recordToBlob,
	recordToFile,
	type BrowserRecordOptions,
	type BrowserRecordFileOptions,
} from "./record.js";

export { replayBlob, type BrowserReplayOptions } from "./replay.js";
