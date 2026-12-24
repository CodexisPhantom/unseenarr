<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';
	import {
		DOWNLOAD_NUMBER_FIELDS,
		downloadChanges,
		downloadDraftOf,
		numberFieldErrors,
		syncDraft,
		type DownloadDraft,
		type DownloadSettings
	} from '#lib/settings-forms.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['download-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/downloads');
			if (!data) throw new Error(error?.detail ?? 'The download settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<DownloadDraft>({ stalledTimeoutMinutes: 360, compatRefreshIntervalSeconds: 5 });
	let loaded: DownloadSettings | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		draft = untrack(() => syncDraft(draft, loaded, data, downloadDraftOf, downloadChanges));
		loaded = data;
	});

	const missingFields = $derived(
		settings.data ? numberFieldErrors(draft, DOWNLOAD_NUMBER_FIELDS) : {}
	);
	const hasEmptyNumber = $derived(Object.keys(missingFields).length > 0);
	const body = $derived(settings.data ? downloadChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: {
			stalledTimeoutMinutes?: number;
			compatRefreshIntervalSeconds?: number;
		}) => {
			const { data, error } = await api.PUT('/api/v1/settings/downloads', { body: patch });
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: (saved) => {
			if (saved) {
				draft = downloadDraftOf(saved);
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: DOWNLOAD_NUMBER_FIELDS
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['download-settings'] })
	}));
</script>

<section aria-labelledby="downloads-settings-title">
	<h2 id="downloads-settings-title" class="text-lg font-semibold">Downloads</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		When a download counts as stalled, and how often the compatibility API may poll the download
		clients.
	</p>

	{#if settings.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if settings.isError}
		<p class="mt-4 text-destructive">{settings.error.message}</p>
	{:else}
		{@const current = settings.data}
		<form
			class="mt-4 grid max-w-xl gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!dirty || hasEmptyNumber || save.isPending) return;
				save.mutate(body);
			}}
		>
			<div class="grid gap-2">
				<Label for="downloads-stalled-timeout">Stall timeout, in minutes</Label>
				<Input
					id="downloads-stalled-timeout"
					type="number"
					step="1"
					min="0"
					max="525600"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('stalledTimeoutMinutes')}
					bind:value={draft.stalledTimeoutMinutes}
				/>
				<FieldError
					message={fieldErrors.stalledTimeoutMinutes ?? missingFields.stalledTimeoutMinutes}
				/>
				<p class="text-xs text-muted-foreground">
					A download with no progress for this long is marked failed. Zero turns the check off.
				</p>
				{#if current.overridden.includes('stalledTimeoutMinutes')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="downloads-compat-refresh">Compatibility API refresh, in seconds</Label>
				<Input
					id="downloads-compat-refresh"
					type="number"
					step="1"
					min="0"
					max="86400"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('compatRefreshIntervalSeconds')}
					bind:value={draft.compatRefreshIntervalSeconds}
				/>
				<FieldError
					message={fieldErrors.compatRefreshIntervalSeconds ??
						missingFields.compatRefreshIntervalSeconds}
				/>
				<p class="text-xs text-muted-foreground">
					Minimum seconds between compatibility-triggered client polls and how long queue reads
					reuse live status. Zero turns both bounds off.
				</p>
				{#if current.overridden.includes('compatRefreshIntervalSeconds')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" class="w-fit" disabled={!dirty || hasEmptyNumber || save.isPending}>
					Save
				</Button>
			{/if}
		</form>
	{/if}
</section>
