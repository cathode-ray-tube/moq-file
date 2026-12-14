export function safeComponent(value: string): string {
	const encoded = Buffer.from(value, "utf8").toString("hex");
	return encoded || "empty";
}

export function selected(
	name: string,
	include: string[],
	exclude: string[],
): boolean {
	return (
		(include.length === 0 || include.includes(name)) &&
		!exclude.includes(name)
	);
}

export function catalogTrackNames(catalog: unknown): string[] {
	if (!catalog || typeof catalog !== "object") return [];

	const root = catalog as Record<string, any>;
	const names = new Set<string>();

	for (const sectionName of ["video", "audio"]) {
		const renditions = root[sectionName]?.renditions;
		if (renditions && typeof renditions === "object") {
			for (const name of Object.keys(renditions)) names.add(name);
		}
	}

	const jsonTracks = root.json?.tracks;
	if (jsonTracks && typeof jsonTracks === "object") {
		for (const name of Object.keys(jsonTracks)) names.add(name);
	}

	return [...names];
}

export function formatDuration(milliseconds: number): string {
	const seconds = Math.floor(milliseconds / 1000);
	const hours = Math.floor(seconds / 3600);
	const minutes = Math.floor((seconds % 3600) / 60);
	const remainder = seconds % 60;

	return hours > 0
		? `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}:${String(remainder).padStart(2, "0")}`
		: `${String(minutes).padStart(2, "0")}:${String(remainder).padStart(2, "0")}`;
}
