import type { RandomAccessReader } from "./io.js";
import * as ed25519 from "@noble/ed25519";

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
	getPublicKey(key: CryptoKey, keyUsages: KeyUsage[]): Promise<CryptoKey>;
	exportKey(format: "raw-public", key: CryptoKey): Promise<ArrayBuffer>;
};

function subtleCrypto(): SubtleCrypto {
	if (!globalThis.crypto?.subtle) {
		throw new Error("Web Crypto API is unavailable");
	}
	return globalThis.crypto.subtle;
}

function cryptoBytes(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
	return Uint8Array.from(bytes);
}

function concat(...parts: Uint8Array[]): Uint8Array {
	const result = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
	let offset = 0;
	for (const part of parts) {
		result.set(part, offset);
		offset += part.length;
	}
	return result;
}

function checkRange(offset: number, length: number): void {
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

function encodeU64(value: number): Uint8Array {
	checkRange(value, 0);
	const result = new Uint8Array(8);
	new DataView(result.buffer).setBigUint64(0, BigInt(value), false);
	return result;
}

export function toHex(bytes: Uint8Array): string {
	return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export function fromHex(value: string, label: string): Uint8Array {
	if (value.length % 2 !== 0 || !/^[0-9a-f]*$/.test(value)) {
		throw new Error(`${label} must be lowercase hexadecimal`);
	}
	const result = new Uint8Array(value.length / 2);
	for (let i = 0; i < result.length; i++) {
		result[i] = Number.parseInt(value.slice(i * 2, i * 2 + 2), 16);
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
	checkRange(offset, length);
	const bytes = await reader.read(offset, length);
	if (bytes.byteLength !== length) {
		throw new Error("truncated integrity section");
	}

	const hash = await sha256(
		concat(LEAF_DOMAIN, encodeU64(offset), encodeU64(length), bytes),
	);
	return { name, offset, length, hash: toHex(hash) };
}

export async function hashBytes(
	name: string,
	offset: number,
	bytes: Uint8Array,
): Promise<SectionHash> {
	checkRange(offset, bytes.byteLength);
	const copy = bytes.slice();
	return hashRange(
		{
			size: async () => offset + copy.byteLength,
			read: async (readOffset, length) => {
				if (readOffset !== offset || length !== copy.byteLength) {
					throw new RangeError("unexpected in-memory hash range");
				}
				return copy;
			},
		},
		name,
		offset,
		copy.byteLength,
	);
}

export async function merkleRoot(
	sections: readonly SectionHash[],
): Promise<Uint8Array> {
	if (sections.length === 0) {
		throw new Error("integrity manifest must contain at least one section");
	}

	const ordered = [...sections].sort((a, b) => a.offset - b.offset);
	for (let i = 0; i < ordered.length; i++) {
		const current = ordered[i]!;
		checkRange(current.offset, current.length);
		if (i > 0) {
			const previous = ordered[i - 1]!;
			if (previous.offset + previous.length > current.offset) {
				throw new Error("integrity section ranges overlap");
			}
		}
	}

	let level = ordered.map((section) => {
		const hash = fromHex(section.hash, "section hash");
		if (hash.length !== 32) throw new Error("section hash must be 32 bytes");
		return hash;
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

function ed25519Pkcs8(keyBytes: Uint8Array): Uint8Array {
	if (keyBytes.length !== 32) {
		throw new Error("Ed25519 private key must be exactly 32 bytes");
	}
	// RFC 8410 PKCS#8 wrapper around the 32-byte Ed25519 private-key value.
	return concat(
		Uint8Array.from([
			0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06,
			0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
		]),
		keyBytes,
	);
}

async function mlDsaPrivateKey(
	algorithm: SignatureAlgorithm,
	keyBytes: Uint8Array,
): Promise<CryptoKey> {
	const name = ML_DSA_NAME[algorithm];
	if (!name) throw new Error("algorithm is not an ML-DSA variant");
	if (keyBytes.length !== 32) {
		throw new Error(`${name} private-key bytes must be exactly 32 bytes`);
	}
	return (subtleCrypto() as MlDsaSubtleCrypto).importKey(
		"raw-seed",
		cryptoBytes(keyBytes),
		{ name },
		false,
		["sign"],
	);
}

async function mlDsaPublicKey(privateKey: CryptoKey): Promise<Uint8Array> {
	const subtle = subtleCrypto() as MlDsaSubtleCrypto;
	const publicKey = await subtle.getPublicKey(privateKey, ["verify"]);
	return new Uint8Array(await subtle.exportKey("raw-public", publicKey));
}

export async function signRoot(
	algorithm: SignatureAlgorithm,
	keyBytes: Uint8Array,
	root: Uint8Array,
): Promise<SignatureManifest> {
	const message = signingMessage(root);
	let publicKey: Uint8Array;
	let signature: Uint8Array;

	if (algorithm === "ed25519") {
		if (keyBytes.length !== 32) {
			throw new Error("Ed25519 private key must be exactly 32 bytes");
		}
		publicKey = await ed25519.getPublicKeyAsync(keyBytes);
		signature = await ed25519.signAsync(message, keyBytes);
	} else {
		const name = ML_DSA_NAME[algorithm];
		if (!name) throw new Error("unsupported signature algorithm");
		const privateKey = await mlDsaPrivateKey(algorithm, keyBytes);
		publicKey = await mlDsaPublicKey(privateKey);
		signature = new Uint8Array(
			await subtleCrypto().sign({ name }, privateKey, cryptoBytes(message)),
		);
	}

	return {
		algorithm,
		public_key: toHex(publicKey),
		signature: toHex(signature),
	};
}

export async function verifySignature(
	manifest: SignatureManifest,
	root: Uint8Array,
): Promise<boolean> {
	const publicKey = fromHex(manifest.public_key, "public key");
	const signature = fromHex(manifest.signature, "signature");
	const message = signingMessage(root);

	if (manifest.algorithm === "ed25519") {
		if (publicKey.length !== 32) {
			throw new Error("Ed25519 public key must be exactly 32 bytes");
		}
		return ed25519.verifyAsync(signature, message, publicKey);
	}

	const name = ML_DSA_NAME[manifest.algorithm];
	if (!name) throw new Error("unsupported signature algorithm");

	const key = await (subtleCrypto() as MlDsaSubtleCrypto).importKey(
		"raw-public",
		cryptoBytes(publicKey),
		{ name },
		false,
		["verify"],
	);
	return subtleCrypto().verify(
		{ name },
		key,
		cryptoBytes(signature),
		cryptoBytes(message),
	);
}
