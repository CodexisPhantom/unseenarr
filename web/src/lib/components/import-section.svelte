<script lang="ts">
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

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['import-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/import');
			if (!data) throw new Error(error?.detail ?? 'The import settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state({ useHardlinks: true, skipFreeSpaceCheck: false, extraFileExtensions: '' });
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		if (settings.data) {
			draft = {
				useHardlinks: settings.data.useHardlinks,
				skipFreeSpaceCheck: settings.data.skipFreeSpaceCheck,
				extraFileExtensions: settings.data.extraFileExtensions
			};
		}
	});

	type ImportPatch = {
		useHardlinks?: boolean;
		skipFreeSpaceCheck?: boolean;
		extraFileExtensions?: string;
	};

	/** Only changed fields, never one an environment variable sets. */
	function changes(
		draft: { useHardlinks: boolean; skipFreeSpaceCheck: boolean; extraFileExtensions: string },
		current: {
			useHardlinks: boolean;
			skipFreeSpaceCheck: boolean;
			extraFileExtensions: string;
			overridden: string[];
		}
	): ImportPatch {
		const body: ImportPatch = {};
		if (
			draft.useHardlinks !== current.useHardlinks &&
			!current.overridden.includes('useHardlinks')
		) {
			body.useHardlinks = draft.useHardlinks;
		}
		if (
			draft.skipFreeSpaceCheck !== current.skipFreeSpaceCheck &&
			!current.overridden.includes('skipFreeSpaceCheck')
		) {
			body.skipFreeSpaceCheck = draft.skipFreeSpaceCheck;
		}
		if (
			draft.extraFileExtensions !== current.extraFileExtensions &&
			!current.overridden.includes('extraFileExtensions')
		) {
			body.extraFileExtensions = draft.extraFileExtensions;
		}
		return body;
	}

	const body = $derived(settings.data ? changes(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: {
			useHardlinks?: boolean;
			skipFreeSpaceCheck?: boolean;
			extraFileExtensions?: string;
		}) => {
			const { error } = await api.PUT('/api/v1/settings/import', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['extraFileExtensions'] });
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
				if (dirty) save.mutate(body);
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
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" disabled={!dirty || save.isPending}>Save</Button>
			{/if}
		</form>
	{/if}
</section>
