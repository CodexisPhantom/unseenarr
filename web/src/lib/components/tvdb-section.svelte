<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import {
		apiKeyNote,
		providerOrder,
		tvdbChanges,
		tvdbDraftOf,
		type TvdbDraft,
		type TvdbSettings
	} from '#lib/metadata-settings.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['tvdb-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/tvdb');
			if (!data) throw new Error(error?.detail ?? 'The TVDB settings could not be loaded.');
			// The generated operations share one `get_settings` name across the
			// settings endpoints, so this response is mistyped as the proxy's.
			return data as unknown as TvdbSettings;
		}
	}));

	let draft = $state<TvdbDraft>({ apiKey: '', firstProvider: 'tmdb' });
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	// Fill the form once the settings arrive, and again after each save.
	$effect(() => {
		if (settings.data) draft = tvdbDraftOf(settings.data);
	});

	const body = $derived(settings.data ? tvdbChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: { apiKey?: string; providerOrder?: string[] }) => {
			const { error } = await api.PUT('/api/v1/settings/tvdb', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['apiKey'],
				aliases: { providerOrder: 'firstProvider' }
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['tvdb-settings'] })
	}));
</script>

<section aria-labelledby="tvdb-title">
	<h2 id="tvdb-title" class="text-lg font-semibold">TVDB</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		Shows can also be looked up on TVDB. The first provider is asked first for a show, the other
		one is the fallback when it has no answer.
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
				<Label for="tvdb-api-key">API key</Label>
				<Input
					id="tvdb-api-key"
					type="password"
					autocomplete="off"
					class="font-mono"
					placeholder="The TVDB API key"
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
				<Label for="tvdb-first-provider">First provider for shows</Label>
				<Select.Root
					type="single"
					value={draft.firstProvider}
					disabled={!manage || current.overridden.includes('providerOrder')}
					onValueChange={(value) => (draft.firstProvider = value)}
				>
					<Select.Trigger id="tvdb-first-provider" class="w-56">
						{draft.firstProvider === 'tvdb' ? 'TVDB first' : 'TMDB first'}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="tmdb" label="TMDB first" />
						<Select.Item value="tvdb" label="TVDB first" />
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.firstProvider} />
				<p class="text-xs text-muted-foreground">
					Now: {providerOrder(current.providerOrder[0] ?? 'tmdb').join(', then ')}.
				</p>
				{#if current.overridden.includes('providerOrder')}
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
