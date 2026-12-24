<script lang="ts">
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
		searchChanges,
		searchDraftOf,
		type SearchDraft,
		type SearchSettings
	} from '#lib/settings-forms.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['search-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/search');
			if (!data) throw new Error(error?.detail ?? 'The search settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<SearchDraft>({
		minimumSeeders: 1,
		missingRunLimit: 10,
		missingSearchDelayMs: 1000
	});
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		if (settings.data) draft = searchDraftOf(settings.data);
	});

	const body = $derived(settings.data ? searchChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: {
			minimumSeeders?: number;
			missingRunLimit?: number;
			missingSearchDelayMs?: number;
		}) => {
			const { error } = await api.PUT('/api/v1/settings/search', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['minimumSeeders', 'missingRunLimit', 'missingSearchDelayMs']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['search-settings'] })
	}));
</script>

<section aria-labelledby="search-title">
	<h2 id="search-title" class="text-lg font-semibold">Search</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		Limits for automatic searches and the pause between two searches. A torrent below the minimum
		seeders is rejected.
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
				save.mutate(body);
			}}
		>
			<div class="grid gap-2">
				<Label for="search-minimum-seeders">Minimum seeders</Label>
				<Input
					id="search-minimum-seeders"
					type="number"
					step="1"
					min="0"
					max="1000000"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('minimumSeeders')}
					bind:value={draft.minimumSeeders}
				/>
				<FieldError message={fieldErrors.minimumSeeders} />
				<p class="text-xs text-muted-foreground">Zero turns the check off.</p>
				{#if current.overridden.includes('minimumSeeders')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="search-run-limit">Wanted items per missing-search run</Label>
				<Input
					id="search-run-limit"
					type="number"
					step="1"
					min="0"
					max="1000000"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('missingRunLimit')}
					bind:value={draft.missingRunLimit}
				/>
				<FieldError message={fieldErrors.missingRunLimit} />
				<p class="text-xs text-muted-foreground">
					Also bounds the compat search commands. Zero searches nothing.
				</p>
				{#if current.overridden.includes('missingRunLimit')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="search-delay">Pause between searches, in milliseconds</Label>
				<Input
					id="search-delay"
					type="number"
					step="1"
					min="0"
					max="3600000"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('missingSearchDelayMs')}
					bind:value={draft.missingSearchDelayMs}
				/>
				<FieldError message={fieldErrors.missingSearchDelayMs} />
				<p class="text-xs text-muted-foreground">
					Between two searches of a missing-search run and between compat searches.
				</p>
				{#if current.overridden.includes('missingSearchDelayMs')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" class="w-fit" disabled={!dirty || save.isPending}>Save</Button>
			{/if}
		</form>
	{/if}
</section>
