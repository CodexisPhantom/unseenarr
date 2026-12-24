<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';
	import {
		IMPORT_NUMBER_FIELDS,
		importChanges,
		importDraftOf,
		numberFieldErrors,
		syncDraft,
		type ImportDraft,
		type ImportSettings
	} from '#lib/settings-forms.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['import-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/import');
			if (!data) throw new Error(error?.detail ?? 'The import settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<ImportDraft>({
		useHardlinks: true,
		skipFreeSpaceCheck: false,
		extraFileExtensions: '',
		requestTimeoutSeconds: 300
	});
	let loaded: ImportSettings | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		draft = untrack(() => syncDraft(draft, loaded, data, importDraftOf, importChanges));
		loaded = data;
	});

	const missingFields = $derived(settings.data ? numberFieldErrors(draft, IMPORT_NUMBER_FIELDS) : {});
	const hasEmptyNumber = $derived(Object.keys(missingFields).length > 0);
	const body = $derived(settings.data ? importChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: {
			useHardlinks?: boolean;
			skipFreeSpaceCheck?: boolean;
			extraFileExtensions?: string;
			requestTimeoutSeconds?: number;
		}) => {
			const { data, error } = await api.PUT('/api/v1/settings/import', { body: patch });
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: (saved) => {
			if (saved) {
				draft = importDraftOf(saved);
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['extraFileExtensions', 'requestTimeoutSeconds']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['import-settings'] })
	}));
</script>

<section aria-labelledby="import-title">
	<h2 id="import-title" class="text-lg font-semibold">Import</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		A completed download is hardlinked into the movie folder when both paths share a filesystem,
		and copied when they do not.
	</p>

	{#if settings.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if settings.isError}
		<p class="mt-4 text-destructive">{settings.error.message}</p>
	{:else}
		{@const current = settings.data}
		{#if current.filesystemWarning}
			<p role="alert" class="mt-4 text-sm text-destructive">{current.filesystemWarning}</p>
		{/if}
		<form
			class="mt-4 grid max-w-xl gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!dirty || hasEmptyNumber || save.isPending) return;
				save.mutate(body);
			}}
		>
			<div class="flex items-center gap-2">
				<Switch
					id="import-use-hardlinks"
					disabled={!manage || current.overridden.includes('useHardlinks')}
					bind:checked={draft.useHardlinks}
				/>
				<Label for="import-use-hardlinks">Hardlink instead of copy</Label>
				{#if current.overridden.includes('useHardlinks')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="flex items-center gap-2">
				<Switch
					id="import-skip-free-space"
					disabled={!manage || current.overridden.includes('skipFreeSpaceCheck')}
					bind:checked={draft.skipFreeSpaceCheck}
				/>
				<Label for="import-skip-free-space">Skip the free-space check</Label>
				{#if current.overridden.includes('skipFreeSpaceCheck')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-1.5">
				<div class="flex items-center gap-2">
					<Label for="import-extra-file-extensions">Subtitle extensions</Label>
					{#if current.overridden.includes('extraFileExtensions')}
						<Badge variant="secondary">Set by an environment variable</Badge>
					{/if}
				</div>
				<Input
					id="import-extra-file-extensions"
					disabled={!manage || current.overridden.includes('extraFileExtensions')}
					bind:value={draft.extraFileExtensions}
				/>
				<FieldError message={fieldErrors.extraFileExtensions} />
				<p class="text-sm text-muted-foreground">
					Comma separated. Empty imports no subtitle files.
				</p>
			</div>
			<div class="grid gap-1.5">
				<div class="flex items-center gap-2">
					<Label for="import-request-timeout">Import source timeout, in seconds</Label>
					{#if current.overridden.includes('requestTimeoutSeconds')}
						<Badge variant="secondary">Set by an environment variable</Badge>
					{/if}
				</div>
				<Input
					id="import-request-timeout"
					type="number"
					step="1"
					min="1"
					max="86400"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('requestTimeoutSeconds')}
					bind:value={draft.requestTimeoutSeconds}
				/>
				<FieldError
					message={fieldErrors.requestTimeoutSeconds ?? missingFields.requestTimeoutSeconds}
				/>
				<p class="text-sm text-muted-foreground">
					Total timeout for each request to an import source, from 1 to 86400 seconds. The 10
					second connect timeout is unchanged.
				</p>
			</div>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" disabled={!dirty || hasEmptyNumber || save.isPending}>Save</Button>
			{/if}
		</form>
	{/if}
</section>
