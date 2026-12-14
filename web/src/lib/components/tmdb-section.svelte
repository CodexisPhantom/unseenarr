<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import {
		apiKeyNote,
		tmdbChanges,
		tmdbDraftOf,
		type TmdbDraft,
		type TmdbSettings
	} from '#lib/metadata-settings.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['tmdb-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/tmdb');
			if (!data) throw new Error(error?.detail ?? 'The TMDB settings could not be loaded.');
			// The generated operations share one `get_settings` name across the
			// settings endpoints, so this response is mistyped as the proxy's.
			return data as unknown as TmdbSettings;
		}
	}));

	let draft = $state<TmdbDraft>({ apiKey: '', language: 'en-US' });
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	// Fill the form once the settings arrive, and again after each save.
	$effect(() => {
		if (settings.data) draft = tmdbDraftOf(settings.data);
	});

	const body = $derived(settings.data ? tmdbChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: { apiKey?: string; language?: string }) => {
			const { error } = await api.PUT('/api/v1/settings/tmdb', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['apiKey', 'language'] });
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['tmdb-settings'] })
	}));
</script>

<section aria-labelledby="tmdb-title">
	<h2 id="tmdb-title" class="text-lg font-semibold">TMDB</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		Movie and show metadata come from TMDB. Search, add and collections need this key. Get one at
		themoviedb.org under Settings, then API.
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
				<Label for="tmdb-api-key">API key</Label>
				<Input
					id="tmdb-api-key"
					type="password"
					autocomplete="off"
					class="font-mono"
					placeholder="A v3 API key or a v4 read access token"
					disabled={!manage || current.overridden.includes('apiKey')}
					bind:value={draft.apiKey}
				/>
				<FieldError message={fieldErrors.apiKey} />
				<p class="text-xs text-muted-foreground">{apiKeyNote(current)}</p>
				{#if current.overridden.includes('apiKey')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="tmdb-language">Language</Label>
				<Input
					id="tmdb-language"
					type="text"
					autocomplete="off"
					class="font-mono"
					placeholder="en-US"
					disabled={!manage || current.overridden.includes('language')}
					bind:value={draft.language}
				/>
				<FieldError message={fieldErrors.language} />
				<p class="text-xs text-muted-foreground">
					The language of the metadata, for example <code>en</code> or <code>en-US</code>.
				</p>
				{#if current.overridden.includes('language')}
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
