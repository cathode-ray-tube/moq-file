export function safeComponent(value: string): string {
	const bytes = new TextEncoder().encode(value);
	let encoded = "";

	for (const byte of bytes) {
		encoded += byte.toString(16).padStart(2, "0");
	}

	return encoded || "empty";
}

export function selected(
	name: string,
	include: readonly string[] = [],
	exclude: readonly string[] = [],
): boolean {
	return (
		(include.length === 0 || include.includes(name)) &&
		!exclude.includes(name)
	);
}

export function catalogTrackNames(catalog: unknown): string[] {
	if (!catalog || typeof catalog !== "object") return [];

	const root = catalog as Record<string, unknown>;
	const names = new Set<string>();

	for (const sectionName of ["video", "audio"]) {
		const section = root[sectionName];
		if (!section || typeof section !== "object") continue;

		const renditions = (section as Record<string, unknown>).renditions;
		if (renditions && typeof renditions === "object") {
			for (const name of Object.keys(renditions)) names.add(name);
		}
	}

	const json = root.json;
	if (json && typeof json === "object") {
		const tracks = (json as Record<string, unknown>).tracks;
		if (tracks && typeof tracks === "object") {
			for (const name of Object.keys(tracks)) names.add(name);
		}
	}

	return [...names];
}

export function formatDuration(milliseconds: number): string {
	const safeMilliseconds = Number.isFinite(milliseconds)
		? Math.max(0, milliseconds)
		: 0;
	const seconds = Math.floor(safeMilliseconds / 1000);
	const hours = Math.floor(seconds / 3600);
	const minutes = Math.floor((seconds % 3600) / 60);
	const remainder = seconds % 60;

	return hours > 0
		? `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}:${String(remainder).padStart(2, "0")}`
		: `${String(minutes).padStart(2, "0")}:${String(remainder).padStart(2, "0")}`;
}
