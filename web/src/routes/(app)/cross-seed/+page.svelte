<script lang="ts">
	import CrossSeedResultsSection from '#lib/components/cross-seed-results-section.svelte';
	import CrossSeedSettingsSection from '#lib/components/cross-seed-settings-section.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import { session } from '#lib/session.svelte.js';

	const canSettings = $derived(session.can('settings:manage'));
	const canResults = $derived(session.can('queue:read'));
</script>

<svelte:head>
	<title>Cross-seed · Unseenarr</title>
</svelte:head>

{#if !canSettings && !canResults}
	<NoAccess anyOf={['queue:read', 'settings:manage']} />
{:else}
	<div>
		<h1 class="text-2xl font-semibold">Cross-seed</h1>
		<p class="mt-1 max-w-3xl text-sm text-muted-foreground">
			Choose where cross-seeding runs, then see what it matched and why a match was rejected.
		</p>
	</div>

	<div class="mt-6 grid gap-10">
		{#if canSettings}
			<CrossSeedSettingsSection />
		{/if}
		{#if canResults}
			<CrossSeedResultsSection />
		{/if}
	</div>
{/if}
