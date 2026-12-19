import type { RandomAccessReader } from "./io.js";

export const INTEGRITY_MAGIC = new TextEncoder().encode("MOQHASH");
export const INTEGRITY_DOMAIN = new TextEncoder().encode("MOQFILE-INTEGRITY-V3");
export const LEAF_DOMAIN = new TextEncoder().encode("MOQFILE-LEAF-V3");
export const NODE_DOMAIN = new TextEncoder().encode("MOQFILE-NODE-V3");
export const CONTAINER_VERSION = 3;

export type SignatureAlgorithm =
	| "ed25519"
	| "mldsa44"
	| "mldsa65"
	| "mldsa87";

export type SectionHash = {
	name: string;
	/** Absolute file offset. */
	offset: number;
	length: number;
	/** Lowercase hex SHA-256 leaf hash. */
	hash: string;
};

export type SignatureManifest = {
	algorithm: SignatureAlgorithm;
	public_key: string;
	signature: string;
};

export type IntegrityManifest = {
	sections: SectionHash[];
	merkle_root: string;
	signature?: SignatureManifest;
};

const ML_DSA_NAME: Partial<Record<SignatureAlgorithm, string>> = {
	mldsa44: "ML-DSA-44",
	mldsa65: "ML-DSA-65",
	mldsa87: "ML-DSA-87",
};

type MlDsaSubtleCrypto = SubtleCrypto & {
	importKey(
		format: "raw-seed",
		keyData: BufferSource,
		algorithm: Algorithm,
		extractable: boolean,
		keyUsages: KeyUsage[],
	): Promise<CryptoKey>;
	importKey(
		format: "raw-public",
		keyData: BufferSource,
		algorithm: Algorithm,
		extractable: boolean,
		keyUsages: KeyUsage[],
	): Promise<CryptoKey>;
};

function checkedRange(offset: number, length: number): void {
	if (
		!Number.isSafeInteger(offset) ||
		!Number.isSafeInteger(length) ||
		offset < 0 ||
		length < 0 ||
		!Number.isSafeInteger(offset + length)
	) {
		throw new RangeError("invalid integrity section range");
	}
}

function cryptoBytes(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
	return Uint8Array.from(bytes);
}

function subtleCrypto(): SubtleCrypto {
	if (!globalThis.crypto?.subtle) {
		throw new Error("Web Crypto API is unavailable");
	}
	return globalThis.crypto.subtle;
}

function toHex(bytes: Uint8Array): string {
	let result = "";
	for (const byte of bytes) result += byte.toString(16).padStart(2, "0");
	return result;
}

function fromHex(value: string, label: string): Uint8Array {
	if (value.length % 2 !== 0 || !/^[0-9a-f]*$/.test(value)) {
		throw new Error(`${label} must be lowercase hexadecimal`);
	}
	const result = new Uint8Array(value.length / 2);
	for (let i = 0; i < result.length; i++) {
		result[i] = Number.parseInt(value.slice(i * 2, i * 2 + 2), 16);
	}
	return result;
}

function encodeU64(value: number): Uint8Array {
	checkedRange(value, 0);
	const bytes = new Uint8Array(8);
	new DataView(bytes.buffer).setBigUint64(0, BigInt(value), false);
	return bytes;
}

function concat(...parts: Uint8Array[]): Uint8Array {
	const length = parts.reduce((sum, part) => sum + part.length, 0);
	const result = new Uint8Array(length);
	let offset = 0;
	for (const part of parts) {
		result.set(part, offset);
		offset += part.length;
	}
	return result;
}

async function sha256(bytes: Uint8Array): Promise<Uint8Array> {
	return new Uint8Array(
		await subtleCrypto().digest("SHA-256", cryptoBytes(bytes)),
	);
}

export async function hashRange(
	reader: RandomAccessReader,
	name: string,
	offset: number,
	length: number,
): Promise<SectionHash> {
	checkedRange(offset, length);
	const data = await reader.read(offset, length);
	if (data.byteLength !== length) throw new Error("truncated integrity section");

	const hash = await sha256(
		concat(LEAF_DOMAIN, encodeU64(offset), encodeU64(length), data),
	);
	return { name, offset, length, hash: toHex(hash) };
}

export async function merkleRoot(
	sections: readonly SectionHash[],
): Promise<Uint8Array> {
	if (sections.length === 0) {
		throw new Error("integrity manifest must contain at least one section");
	}

	const ordered = [...sections].sort((a, b) => a.offset - b.offset);
	for (let i = 0; i < ordered.length; i++) {
		const section = ordered[i]!;
		checkedRange(section.offset, section.length);
		if (i > 0) {
			const previous = ordered[i - 1]!;
			if (previous.offset + previous.length > section.offset) {
				throw new Error("integrity section ranges overlap");
			}
		}
	}

	let level = ordered.map((section) => {
		const bytes = fromHex(section.hash, "section hash");
		if (bytes.length !== 32) throw new Error("section hash must be 32 bytes");
		return bytes;
	});

	while (level.length > 1) {
		const next: Uint8Array[] = [];
		for (let i = 0; i < level.length; i += 2) {
			const left = level[i]!;
			const right = level[i + 1] ?? left;
			next.push(await sha256(concat(NODE_DOMAIN, left, right)));
		}
		level = next;
	}
	return level[0]!;
}

export function signingMessage(root: Uint8Array): Uint8Array {
	if (root.length !== 32) throw new Error("Merkle root must be 32 bytes");
	const version = new Uint8Array(4);
	new DataView(version.buffer).setUint32(0, CONTAINER_VERSION, false);
	return concat(INTEGRITY_DOMAIN, version, root);
}

export async function verifySignature(
	manifest: SignatureManifest,
	root: Uint8Array,
): Promise<boolean> {
	const algorithm = manifest.algorithm;
	const publicKey = fromHex(manifest.public_key, "public key");
	const signature = fromHex(manifest.signature, "signature");

	if (algorithm === "ed25519") {
		if (publicKey.length !== 32) {
			throw new Error("Ed25519 public key must be exactly 32 bytes");
		}
		const key = await subtleCrypto().importKey(
			"raw",
			cryptoBytes(publicKey),
			{ name: "Ed25519" },
			false,
			["verify"],
		);
		return subtleCrypto().verify(
			{ name: "Ed25519" },
			key,
			cryptoBytes(signature),
			cryptoBytes(signingMessage(root)),
		);
	}

	const algorithmName = ML_DSA_NAME[algorithm];
	if (!algorithmName) throw new Error("unsupported signature algorithm");

	const subtle = subtleCrypto() as MlDsaSubtleCrypto;
	const key = await subtle.importKey(
		"raw-public",
		cryptoBytes(publicKey),
		{ name: algorithmName },
		false,
		["verify"],
	);
	return subtle.verify(
		{ name: algorithmName },
		key,
		cryptoBytes(signature),
		cryptoBytes(signingMessage(root)),
	);
}

export async function importMlDsaPrivateKey(
	algorithm: SignatureAlgorithm,
	seed: Uint8Array,
): Promise<CryptoKey> {
	const algorithmName = ML_DSA_NAME[algorithm];
	if (!algorithmName) throw new Error("algorithm is not an ML-DSA variant");
	if (seed.length !== 32) {
		throw new Error(`${algorithmName} private key seed must be exactly 32 bytes`);
	}

	const subtle = subtleCrypto() as MlDsaSubtleCrypto;
	return subtle.importKey(
		"raw-seed",
		cryptoBytes(seed),
		{ name: algorithmName },
		false,
		["sign"],
	);
}

export { fromHex, toHex };
