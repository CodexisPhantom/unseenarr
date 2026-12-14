<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import {
		COLON_OPTIONS,
		MULTI_EPISODE_OPTIONS,
		changes,
		draftOf,
		previewBody,
		type NamingDraft,
		type NamingPreview
	} from '#lib/naming.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['naming-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/naming');
			if (!data) throw new Error(error?.detail ?? 'The naming settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<NamingDraft>({
		movieFolder: '',
		movieFile: '',
		renameMovies: false,
		showFolder: '',
		seasonFolder: '',
		specialsFolder: '',
		episodeStandard: '',
		episodeDaily: '',
		episodeAnime: '',
		multiEpisodeStyle: 'prefixed_range',
		renameEpisodes: false,
		replaceIllegalCharacters: true,
		colonReplacement: 'smart'
	});
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});
	let preview = $state<NamingPreview | null>(null);
	let previewFailure = $state('');
	let previewSequence = 0;

	// Fill the form once the settings arrive, and again after each save.
	$effect(() => {
		if (settings.data) draft = draftOf(settings.data);
	});

	// Show the example names for the draft, a moment after the last change.
	$effect(() => {
		if (!settings.data) return;
		const body = previewBody(draft);
		const sequence = ++previewSequence;
		const timer = setTimeout(async () => {
			const { data, error } = await api.POST('/api/v1/settings/naming/preview', { body });
			if (sequence !== previewSequence) return;
			if (data) {
				preview = data;
				previewFailure = '';
			} else {
				preview = null;
				previewFailure = error?.detail ?? error?.title ?? 'The preview failed.';
			}
		}, 300);
		return () => clearTimeout(timer);
	});

	const body = $derived(settings.data ? changes(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);
	const colonLabel = $derived(
		COLON_OPTIONS.find((option) => option.value === draft.colonReplacement)?.label ??
			draft.colonReplacement
	);
	const multiEpisodeLabel = $derived(
		MULTI_EPISODE_OPTIONS.find((option) => option.value === draft.multiEpisodeStyle)?.label ??
			draft.multiEpisodeStyle
	);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: Partial<NamingDraft>) => {
			const { error } = await api.PUT('/api/v1/settings/naming', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['movieFolder', 'movieFile', 'colonReplacement']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['naming-settings'] })
	}));
</script>

<section aria-labelledby="naming-title">
	<h2 id="naming-title" class="text-lg font-semibold">Naming</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		The folder and file name of an imported movie or episode. Tokens such as
		<code>{'{Movie Title}'}</code>, <code>{'{Series Title}'}</code>,
		<code>{'{season:00}'}</code> and <code>{'{Quality Full}'}</code> fill in the names. The
		preview shows the example movie and the example show.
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
				<Label for="naming-movie-folder">Movie folder</Label>
				<Input
					id="naming-movie-folder"
					type="text"
					autocomplete="off"
					class="font-mono"
					disabled={!manage || current.overridden.includes('movieFolder')}
					bind:value={draft.movieFolder}
				/>
				<FieldError message={fieldErrors.movieFolder} />
				{#if preview}
					<p class="text-xs text-muted-foreground">
						Example folder: <code>{preview.movieFolderExample}</code>
					</p>
				{/if}
				{#if current.overridden.includes('movieFolder')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="naming-movie-file">Movie file</Label>
				<Input
					id="naming-movie-file"
					type="text"
					autocomplete="off"
					class="font-mono"
					disabled={!manage || current.overridden.includes('movieFile')}
					bind:value={draft.movieFile}
				/>
				<FieldError message={fieldErrors.movieFile} />
				{#if preview}
					<p class="text-xs text-muted-foreground">
						Example file: <code>{preview.movieFileExample}</code>
					</p>
				{/if}
				{#if current.overridden.includes('movieFile')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="flex items-center gap-2">
				<Switch
					id="naming-rename-movies"
					disabled={!manage || current.overridden.includes('renameMovies')}
					bind:checked={draft.renameMovies}
				/>
				<Label for="naming-rename-movies">Rename a movie to the file template on import</Label>
				{#if current.overridden.includes('renameMovies')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="flex items-center gap-2">
				<Switch
					id="naming-replace-illegal"
					disabled={!manage || current.overridden.includes('replaceIllegalCharacters')}
					bind:checked={draft.replaceIllegalCharacters}
				/>
				<Label for="naming-replace-illegal">Replace illegal characters</Label>
				{#if current.overridden.includes('replaceIllegalCharacters')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="naming-colon-replacement">Colon replacement</Label>
				<Select.Root
					type="single"
					value={draft.colonReplacement}
					disabled={!manage || current.overridden.includes('colonReplacement')}
					onValueChange={(value) => (draft.colonReplacement = value)}
				>
					<Select.Trigger id="naming-colon-replacement" class="w-56">
						{colonLabel}
					</Select.Trigger>
					<Select.Content>
						{#each COLON_OPTIONS as option (option.value)}
							<Select.Item value={option.value} label={option.label} />
						{/each}
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.colonReplacement} />
				{#if current.overridden.includes('colonReplacement')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<h3 class="text-base font-semibold">Shows</h3>
			<div class="grid gap-2">
				<Label for="naming-show-folder">Show folder</Label>
				<Input
					id="naming-show-folder"
					type="text"
					autocomplete="off"
					class="font-mono"
					disabled={!manage || current.overridden.includes('showFolder')}
					bind:value={draft.showFolder}
				/>
				{#if preview}
					<p class="text-xs text-muted-foreground">
						Example folder: <code>{preview.showFolderExample}</code>
					</p>
				{/if}
				{#if current.overridden.includes('showFolder')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="naming-season-folder">Season folder</Label>
				<Input
					id="naming-season-folder"
					type="text"
					autocomplete="off"
					class="font-mono"
					disabled={!manage || current.overridden.includes('seasonFolder')}
					bind:value={draft.seasonFolder}
				/>
				{#if preview}
					<p class="text-xs text-muted-foreground">
						Example folder: <code>{preview.seasonFolderExample}</code>
					</p>
				{/if}
				{#if current.overridden.includes('seasonFolder')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="naming-specials-folder">Specials folder</Label>
				<Input
					id="naming-specials-folder"
					type="text"
					autocomplete="off"
					class="font-mono"
					disabled={!manage || current.overridden.includes('specialsFolder')}
					bind:value={draft.specialsFolder}
				/>
				{#if preview}
					<p class="text-xs text-muted-foreground">
						Example folder: <code>{preview.specialsFolderExample}</code>
					</p>
				{/if}
				{#if current.overridden.includes('specialsFolder')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="naming-episode-standard">Standard episode file</Label>
				<Input
					id="naming-episode-standard"
					type="text"
					autocomplete="off"
					class="font-mono"
					disabled={!manage || current.overridden.includes('episodeStandard')}
					bind:value={draft.episodeStandard}
				/>
				{#if preview}
					<p class="text-xs text-muted-foreground">
						Example file: <code>{preview.episodeStandardExample}</code>
					</p>
				{/if}
				{#if current.overridden.includes('episodeStandard')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="naming-episode-daily">Daily episode file</Label>
				<Input
					id="naming-episode-daily"
					type="text"
					autocomplete="off"
					class="font-mono"
					disabled={!manage || current.overridden.includes('episodeDaily')}
					bind:value={draft.episodeDaily}
				/>
				{#if preview}
					<p class="text-xs text-muted-foreground">
						Example file: <code>{preview.episodeDailyExample}</code>
					</p>
				{/if}
				{#if current.overridden.includes('episodeDaily')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="naming-episode-anime">Anime episode file</Label>
				<Input
					id="naming-episode-anime"
					type="text"
					autocomplete="off"
					class="font-mono"
					disabled={!manage || current.overridden.includes('episodeAnime')}
					bind:value={draft.episodeAnime}
				/>
				{#if preview}
					<p class="text-xs text-muted-foreground">
						Example file: <code>{preview.episodeAnimeExample}</code>
					</p>
				{/if}
				{#if current.overridden.includes('episodeAnime')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="naming-multi-episode-style">Multi-episode style</Label>
				<Select.Root
					type="single"
					value={draft.multiEpisodeStyle}
					disabled={!manage || current.overridden.includes('multiEpisodeStyle')}
					onValueChange={(value) => (draft.multiEpisodeStyle = value)}
				>
					<Select.Trigger id="naming-multi-episode-style" class="w-56">
						{multiEpisodeLabel}
					</Select.Trigger>
					<Select.Content>
						{#each MULTI_EPISODE_OPTIONS as option (option.value)}
							<Select.Item value={option.value} label={option.label} />
						{/each}
					</Select.Content>
				</Select.Root>
				{#if current.overridden.includes('multiEpisodeStyle')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="flex items-center gap-2">
				<Switch
					id="naming-rename-episodes"
					disabled={!manage || current.overridden.includes('renameEpisodes')}
					bind:checked={draft.renameEpisodes}
				/>
				<Label for="naming-rename-episodes">Rename an episode to its file template on import</Label>
				{#if current.overridden.includes('renameEpisodes')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			{#if previewFailure}
				<p role="alert" class="text-sm text-destructive">Preview: {previewFailure}</p>
			{/if}
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" class="w-fit" disabled={!dirty || save.isPending}>Save</Button>
			{/if}
		</form>
	{/if}
</section>
