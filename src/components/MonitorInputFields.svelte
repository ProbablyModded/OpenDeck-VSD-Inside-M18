<script lang="ts">
	import type { MonitorInfo, MonitorInputTarget } from "$lib/monitorControl";
	import { inputOptions } from "$lib/monitorControl";
	import { createEventDispatcher } from "svelte";

	export let value: MonitorInputTarget;
	export let monitors: MonitorInfo[] = [];
	export let error = "";
	export let label = "Monitor input";

	const dispatch = createEventDispatcher<{ change: MonitorInputTarget }>();
	$: options = inputOptions(value.mode);
	let customSelected = false;
	$: isCustom = customSelected || (value.value !== 0 && !options.some((option) => option.value === value.value));

	function change(patch: Partial<MonitorInputTarget>) {
		dispatch("change", { ...value, ...patch });
	}

	function setMode(mode: string) {
		customSelected = false;
		change({ mode: mode === "lgAlt" ? "lgAlt" : "standard", value: 0 });
	}

	function setInput(selected: string) {
		customSelected = selected === "custom";
		change({ value: customSelected ? 0 : Number(selected) });
	}
</script>

<div class="flex flex-col gap-2" role="group" aria-label={label}>
	<label class="field">
		<span class="label">Monitor</span>
		<select class="select" value={value.displayId} on:change={(event) => change({ displayId: event.currentTarget.value })}>
			<option value="">Only connected external monitor (automatic)</option>
			{#each monitors as monitor}<option value={monitor.id}>{monitor.name} · {monitor.serial}</option>{/each}
		</select>
	</label>
	<label class="field">
		<span class="label">Control method</span>
		<select class="select" value={value.mode} on:change={(event) => setMode(event.currentTarget.value)}>
			<option value="standard">Standard DDC/CI</option>
			<option value="lgAlt">LG alternate DDC/CI</option>
		</select>
	</label>
	<label class="field">
		<span class="label">Input</span>
		<select class="select" value={isCustom ? "custom" : String(value.value)} on:change={(event) => setInput(event.currentTarget.value)}>
			<option value="0">Choose an input…</option>
			{#each options as option}<option value={option.value}>{option.label}</option>{/each}
			<option value="custom">Custom code…</option>
		</select>
	</label>
	{#if isCustom}
		<label class="field">
			<span class="label">Custom DDC input code</span>
			<input class="input" type="number" min="1" max="255" step="1" value={value.value} on:input={(event) => change({ value: Number(event.currentTarget.value) })} />
		</label>
	{/if}
	{#if error}<p class="hint text-red-400">{error}</p>{/if}
	<p class="hint">Sends DDC/CI directly from OpenDeck. The lock-screen path is enabled; verify the physical monitor responds in both states. LG alternate mode uses VCP 0xF4.</p>
</div>
