<script lang="ts">
	import AiLimitsSection from '#lib/components/ai-limits-section.svelte';
	import AiProvidersSection from '#lib/components/ai-providers-section.svelte';
	import DownloadClientsSection from '#lib/components/download-clients-section.svelte';
	import DownloadsSection from '#lib/components/downloads-section.svelte';
	import ImportSection from '#lib/components/import-section.svelte';
	import LibrariesSection from '#lib/components/libraries-section.svelte';
	import NamingSection from '#lib/components/naming-section.svelte';
	import ProxySection from '#lib/components/proxy-section.svelte';
	import RecycleBinSection from '#lib/components/recycle-bin-section.svelte';
	import RequestsSection from '#lib/components/requests-section.svelte';
	import RetentionSection from '#lib/components/retention-section.svelte';
	import RootFoldersSection from '#lib/components/root-folders-section.svelte';
	import ScoringSection from '#lib/components/scoring-section.svelte';
	import SearchSection from '#lib/components/search-section.svelte';
	import SecuritySection from '#lib/components/security-section.svelte';
	import TasksSection from '#lib/components/tasks-section.svelte';
	import TmdbSection from '#lib/components/tmdb-section.svelte';
	import TvdbSection from '#lib/components/tvdb-section.svelte';
	import { session } from '#lib/session.svelte.js';
</script>

<svelte:head>
	<title>Settings · Unseenarr</title>
</svelte:head>

<h1 class="text-2xl font-semibold">Settings</h1>

<div class="mt-6 grid gap-10">
	{#if session.can('settings:read')}
		<LibrariesSection />
		<RootFoldersSection />
		<TmdbSection />
		<TvdbSection />
		<TasksSection />
		<SearchSection />
		<DownloadsSection />
		<RequestsSection />
	{/if}
	{#if session.can('settings:read')}
		<ProxySection />
	{/if}
	{#if session.can('clients:read')}
		<DownloadClientsSection />
	{/if}
	{#if session.can('settings:read')}
		<ImportSection />
	{/if}
	{#if session.can('settings:read')}
		<NamingSection />
	{/if}
	{#if session.can('settings:read')}
		<RecycleBinSection />
	{/if}
	{#if session.can('settings:read')}
		<RetentionSection />
		<ScoringSection />
	{/if}
	<SecuritySection />
	{#if session.can('settings:read')}
		<AiLimitsSection />
	{/if}
	{#if session.can('ai:manage')}
		<AiProvidersSection />
	{/if}
</div>
