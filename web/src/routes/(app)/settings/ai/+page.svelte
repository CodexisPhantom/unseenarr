<script lang="ts">
	import AiLimitsSection from '#lib/components/ai-limits-section.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import { session } from '#lib/session.svelte.js';
</script>

<svelte:head>
	<title>AI limits · Unseenarr</title>
</svelte:head>

{#if !session.can('settings:read')}
	<NoAccess anyOf={['settings:read']} />
{:else}
	<h1 class="text-2xl font-semibold">Settings</h1>
	<div class="mt-6 max-w-xl">
		<AiLimitsSection />
	</div>
{/if}
