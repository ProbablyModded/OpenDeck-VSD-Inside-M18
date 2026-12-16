import { convertLegacyMonitorEntries, inputOptions, legacyBetterDisplayInput, restoreLegacyMonitorEntries, type MonitorSwitchEntry } from "../src/lib/monitorControl.ts";

declare const Deno: { test(name: string, callback: () => void): void };

function assert(condition: boolean, message: string): void {
	if (!condition) throw new Error(message);
}

Deno.test("LG alternate input choices preserve the user's Mac and Windows codes", () => {
	const options = inputOptions("lgAlt");
	assert(options.find((option) => option.value === 145)?.label === "HDMI 2", "145 is HDMI 2");
	assert(options.find((option) => option.value === 208)?.label === "DisplayPort 1", "208 is DisplayPort 1");
});

Deno.test("the known BetterDisplay command can be converted without changing state artwork", () => {
	const command = "'/Applications/BetterDisplay.app/Contents/MacOS/BetterDisplay' set -UUID=EXAMPLE -ddcAlt=145 -vcp=inputSelectAlt";
	const target = legacyBetterDisplayInput(command);
	assert(target?.displayId === "" && target.mode === "lgAlt" && target.value === 145, "recognized LG alternate command");
	assert(legacyBetterDisplayInput("m1ddc set input-alt 145") === undefined, "other commands are not silently converted");
	assert(legacyBetterDisplayInput("'/Applications/BetterDisplay.app/Contents/MacOS/BetterDisplay' set -ddcAlt=999 -vcp=inputSelectAlt") === undefined, "invalid input rejected");
	const entries: (MonitorSwitchEntry & { down: string; up: string; display: string; image?: string })[] = [
		{ command, down: "[r(79)]", up: "", display: "F18", image: "mac.png" },
		{ command: "echo keep", down: "", up: "", display: "other" },
	];
	const converted = convertLegacyMonitorEntries(entries, "lg-port");
	assert(converted[0].monitorInput?.displayId === "lg-port" && converted[0].previousCommand === command, "native target and rollback command saved");
	assert(converted[0].down === entries[0].down && converted[0].display === entries[0].display && converted[0].image === entries[0].image, "entry appearance unchanged");
	assert(converted[1].command === "echo keep", "unrecognized command unchanged");
	const restored = restoreLegacyMonitorEntries(converted);
	assert(restored[0].command === command && !restored[0].monitorInput && restored[0].image === entries[0].image, "previous command restored without changing appearance");
});
