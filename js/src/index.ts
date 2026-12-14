import path from "node:path";
import { record } from "./record.js";
import { replay } from "./replay.js";
import { safeComponent } from "./tracks.js";

function usage(): never {
	console.error(`Usage:
  moq-file record <relay-url> <broadcast-name> [--output FILE] [--include-track NAME] [--exclude-track NAME]
  moq-file replay <relay-url> <file> [--broadcast-name NAME] [--include-track NAME] [--exclude-track NAME]`);
	process.exit(2);
}

function options(args: string[]) {
	const result = { include: [] as string[], exclude: [] as string[] };
	for (let i = 0; i < args.length; i++) {
		if (args[i] === "--include-track") result.include.push(args[++i] ?? usage());
		else if (args[i] === "--exclude-track") result.exclude.push(args[++i] ?? usage());
	}
	return result;
}

async function main(): Promise<void> {
	const [command, relayUrl, subject, ...rest] = process.argv.slice(2);
	if (!command || !relayUrl || !subject) usage();

	const parsed = options(rest);

	if (command === "record") {
		let output = path.join("recordings", `${safeComponent(subject)}.moq`);
		for (let i = 0; i < rest.length; i++) {
			if (rest[i] === "--output") output = rest[++i] ?? usage();
		}
		await record({
			relayUrl,
			broadcastName: subject,
			output,
			...parsed,
		});
		return;
	}

	if (command === "replay") {
		const file = subject;
		let broadcastName: string | undefined;
		for (let i = 0; i < rest.length; i++) {
			if (rest[i] === "--broadcast-name") broadcastName = rest[++i] ?? usage();
		}
		await replay({ relayUrl, file, broadcastName, ...parsed });
		return;
	}

	usage();
}

main().catch((error: unknown) => {
	console.error(error);
	process.exitCode = 1;
});
