<script lang="ts">
	import { page } from '$app/state';
	import { untrack } from 'svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import { resolve } from '$app/paths';
	import ChevronDownIcon from '@lucide/svelte/icons/chevron-down';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import ShowDeleteDialog from '#lib/components/show-delete-dialog.svelte';
	import ShowMonitoredSwitch from '#lib/components/show-monitored-switch.svelte';
	import TitleFilesDialog from '#lib/components/title-files-dialog.svelte';
	import TitleSubtitles from '#lib/components/title-subtitles.svelte';
	import TvSearchDialog from '#lib/components/tv-search-dialog.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { formatDate, formatRuntime, posterUrl } from '#lib/library.js';
	import { qualityName, tvQualityIds } from '#lib/profiles.js';
	import { formatBytes } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';
	import { itemLabel, missingSubtitles } from '#lib/subtitles.js';
	import {
		defaultOpenSeason,
		episodeCode,
		filesForEpisode,
		isValidShowId,
		monitorNewItemsNames,
		monitoredEpisodes,
		searchSummaryText,
		seriesTypeNames,
		seasonLabel,
		unattachedShowProfiles,
		withEpisodeMonitored,
		withSeasonMonitored,
		type Episode,
		type EpisodeFile,
		type Show,
		type TvSearchTarget
	} from '#lib/shows.js';

	const id = $derived(Number(page.params.id));
	const validId = $derived(isValidShowId(id));
	const read = $derived(session.can('library:read'));
	const edit = $derived(session.can('library:edit'));
	const add = $derived(session.can('library:add'));
	const remove = $derived(session.can('library:delete'));
	const canReadProfiles = $derived(session.can('profiles:read'));
	const search = $derived(session.can('search:run'));

	const show = createQuery(() => ({
		queryKey: ['show', id],
		enabled: read && validId,
		retry: false,
		queryFn: async () => {
			const { data, error, response } = await api.GET('/api/v1/shows/{id}', {
				params: { path: { id } }
			});
			if (!data) {
				throw new Error(
					response.status === 404
						? 'This show is not in the library.'
						: (error?.detail ?? 'The show could not be loaded.')
				);
			}
			return data;
		}
	}));

	const allProfiles = createQuery(() => ({
		queryKey: ['quality-profiles'],
		enabled: read && canReadProfiles,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/quality-profiles');
			if (!data) throw new Error(error?.detail ?? 'The profiles could not be loaded.');
			return data;
		}
	}));

	const allTags = createQuery(() => ({
		queryKey: ['tags'],
		enabled: read,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/tags');
			if (!data) throw new Error(error?.detail ?? 'The tags could not be loaded.');
			return data;
		}
	}));

	const files = createQuery(() => ({
		queryKey: ['show', id, 'files'],
		enabled: read && validId && show.isSuccess,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/shows/{id}/files', {
				params: { path: { id } }
			});
			if (!data) throw new Error(error?.detail ?? 'The episode files could not be loaded.');
			return data;
		}
	}));

	const subtitles = createQuery(() => ({
		queryKey: ['show', id, 'subtitles'],
		enabled: read && validId && show.isSuccess,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/shows/{id}/subtitles', {
				params: { path: { id } }
			});
			if (!data) throw new Error(error?.detail ?? 'The subtitles could not be loaded.');
			return data;
		}
	}));

	const languageProfiles = createQuery(() => ({
		queryKey: ['language-profiles'],
		enabled: read && validId && show.isSuccess,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/language-profiles');
			if (!data) throw new Error(error?.detail ?? 'The language profiles could not be loaded.');
			return data;
		}
	}));

	let failure = $state('');
	let searchOpen = $state(false);
	let searchTarget = $state<TvSearchTarget | null>(null);
	let searchSummary = $state('');
	let deleteOpen = $state(false);
	let filesOpen = $state(false);
	let filesMode = $state<'rename' | 'move'>('rename');

	function openFiles(mode: 'rename' | 'move') {
		filesMode = mode;
		filesOpen = true;
	}

	function openEpisodeSearch(episode: Episode) {
		searchTarget = {
			kind: 'episode',
			episodeId: episode.id,
			label: `${episodeCode(episode)} ${episode.title}`
		};
		searchOpen = true;
	}

	function openSeasonSearch(seasonNumber: number) {
		const label = seasonLabel(seasonNumber);
		searchTarget = { kind: 'season', seasonNumber, label };
		searchOpen = true;
	}
	let newProfileId = $state<number | null>(null);
	let removingProfile = $state<{ id: number; name: string } | null>(null);
	let profileFailure = $state('');
	let removingFile = $state<EpisodeFile | null>(null);
	let fileFailure = $state('');
	let regradeFailure = $state('');
	const openSeasons = new SvelteSet<number>();
	let openedFor = $state<number | null>(null);

	// Open the newest season the first time a show loads.
	$effect(() => {
		const current = show.data;
		if (!current || openedFor === current.id) return;
		openedFor = current.id;
		const first = defaultOpenSeason(current);
		openSeasons.clear();
		if (first !== null) openSeasons.add(first);
	});

	function openRemoveProfile(profile: { id: number; qualityProfileId: number }) {
		const name =
			allProfiles.data?.find((entry) => entry.id === profile.qualityProfileId)?.name ??
			`Profile ${profile.qualityProfileId}`;
		profileFailure = '';
		removingProfile = { id: profile.id, name };
	}

	function openRemoveFile(file: EpisodeFile) {
		fileFailure = '';
		removingFile = file;
	}

	function qualityOptions(current: number): number[] {
		return tvQualityIds.includes(current) ? [...tvQualityIds] : [...tvQualityIds, current];
	}

	function toggleSeason(seasonNumber: number) {
		if (openSeasons.has(seasonNumber)) {
			openSeasons.delete(seasonNumber);
		} else {
			openSeasons.add(seasonNumber);
		}
	}

	const offered = $derived(
		show.data ? unattachedShowProfiles(allProfiles.data ?? [], show.data) : []
	);

	const queryClient = useQueryClient();

	const languageProfile = $derived.by(() => {
		const profileId = subtitles.data?.languageProfileId;
		if (profileId == null) return null;
		return languageProfiles.data?.find((profile) => profile.id === profileId) ?? null;
	});

	function patchShow(next: Show) {
		queryClient.setQueryData<Show>(['show', id], next);
		queryClient.setQueryData<Show[]>(['shows'], (list) =>
			list?.map((s) => (s.id === next.id ? next : s))
		);
	}

	function invalidateShow() {
		queryClient.invalidateQueries({ queryKey: ['show', id] });
		queryClient.invalidateQueries({ queryKey: ['shows'] });
	}

	function invalidateFiles() {
		queryClient.invalidateQueries({ queryKey: ['show', id, 'files'] });
		queryClient.invalidateQueries({ queryKey: ['show', id] });
	}

	const regradeFile = createMutation(() => ({
		mutationFn: async (input: { fileId: number; qualityId: number }) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}/files/{fid}', {
				params: { path: { id, fid: input.fileId } },
				body: { qualityId: input.qualityId }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The file could not be re-graded.');
			}
			return data;
		},
		onMutate: () => (regradeFailure = ''),
		onSuccess: () => {
			regradeFailure = '';
			invalidateFiles();
		},
		onError: (error) => (regradeFailure = error.message)
	}));

	const deleteFile = createMutation(() => ({
		mutationFn: async (fid: number) => {
			const { error } = await api.DELETE('/api/v1/shows/{id}/files/{fid}', {
				params: { path: { id, fid } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => {
			removingFile = null;
			fileFailure = '';
			invalidateFiles();
		},
		onError: (error) => (fileFailure = error.message)
	}));

	const seasonToggle = createMutation(() => ({
		mutationFn: async (input: { seasonNumber: number; monitored: boolean }) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}/seasons/{season_number}', {
				params: { path: { id, season_number: input.seasonNumber } },
				body: { monitored: input.monitored }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The season could not be updated.');
			return data;
		},
		onMutate: async (input) => {
			await queryClient.cancelQueries({ queryKey: ['show', id] });
			const previous = queryClient.getQueryData<Show>(['show', id]);
			if (previous) patchShow(withSeasonMonitored(previous, input.seasonNumber, input.monitored));
			return { previous };
		},
		onSuccess: (data) => patchShow(data),
		onError: (error, _input, context) => {
			if (context?.previous) patchShow(context.previous);
			failure = error.message;
		},
		onSettled: invalidateShow
	}));

	const episodeToggle = createMutation(() => ({
		mutationFn: async (input: { episodeId: number; monitored: boolean }) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}/episodes/{episode_id}', {
				params: { path: { id, episode_id: input.episodeId } },
				body: { monitored: input.monitored }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The episode could not be updated.');
			return data;
		},
		onMutate: async (input) => {
			await queryClient.cancelQueries({ queryKey: ['show', id] });
			const previous = queryClient.getQueryData<Show>(['show', id]);
			if (previous) patchShow(withEpisodeMonitored(previous, input.episodeId, input.monitored));
			return { previous };
		},
		onSuccess: (data) => patchShow(data),
		onError: (error, _input, context) => {
			if (context?.previous) patchShow(context.previous);
			failure = error.message;
		},
		onSettled: invalidateShow
	}));

	const addProfile = createMutation(() => ({
		mutationFn: async (qualityProfileId: number) => {
			const { data, error } = await api.POST('/api/v1/shows/{id}/profiles', {
				params: { path: { id } },
				body: { qualityProfileId }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The profile could not be added.');
			return data;
		},
		onSuccess: (data) => {
			patchShow(data);
			newProfileId = null;
		},
		onError: (error) => (failure = error.message)
	}));

	const removeProfile = createMutation(() => ({
		mutationFn: async (pid: number) => {
			const { error } = await api.DELETE('/api/v1/shows/{id}/profiles/{pid}', {
				params: { path: { id, pid } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onMutate: () => (profileFailure = ''),
		onSuccess: () => {
			removingProfile = null;
			profileFailure = '';
			invalidateShow();
		},
		onError: (error) => (profileFailure = error.message)
	}));

	const makePrimary = createMutation(() => ({
		mutationFn: async (primaryProfileId: number) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}', {
				params: { path: { id } },
				body: { primaryProfileId }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The show could not be updated.');
			return data;
		},
		onSuccess: (data) => patchShow(data),
		onError: (error) => (failure = error.message)
	}));

	const seasonFolder = createMutation(() => ({
		mutationFn: async (value: boolean) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}', {
				params: { path: { id } },
				body: { seasonFolder: value }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The show could not be updated.');
			return data;
		},
		onMutate: async (value: boolean) => {
			await queryClient.cancelQueries({ queryKey: ['show', id] });
			const previous = queryClient.getQueryData<Show>(['show', id]);
			if (previous) patchShow({ ...previous, seasonFolder: value });
			return { previous };
		},
		onSuccess: (data) => patchShow(data),
		onError: (error, _value, context) => {
			if (context?.previous) patchShow(context.previous);
			failure = error.message;
		},
		onSettled: invalidateShow
	}));

	const seriesType = createMutation(() => ({
		mutationFn: async (value: string) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}', {
				params: { path: { id } },
				body: { seriesType: value }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The show could not be updated.');
			return data;
		},
		onMutate: async (value: string) => {
			await queryClient.cancelQueries({ queryKey: ['show', id] });
			const previous = queryClient.getQueryData<Show>(['show', id]);
			if (previous) patchShow({ ...previous, seriesType: value });
			return { previous };
		},
		onSuccess: (data) => patchShow(data),
		onError: (error, _value, context) => {
			if (context?.previous) patchShow(context.previous);
			failure = error.message;
		},
		onSettled: invalidateShow
	}));

	const newItems = createMutation(() => ({
		mutationFn: async (monitorNewItems: string) => {
			const { data, error } = await api.PATCH('/api/v1/shows/{id}', {
				params: { path: { id } },
				body: { monitorNewItems }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The show could not be updated.');
			return data;
		},
		onMutate: async (monitorNewItems) => {
			await queryClient.cancelQueries({ queryKey: ['show', id] });
			const previous = queryClient.getQueryData<Show>(['show', id]);
			if (previous) patchShow({ ...previous, monitorNewItems });
			return { previous };
		},
		onSuccess: (data) => patchShow(data),
		onError: (error, _value, context) => {
			if (context?.previous) patchShow(context.previous);
			failure = error.message;
		},
		onSettled: invalidateShow
	}));

	let searchGeneration = 0;
	let searchShowId: number | null = null;

	const searchMissing = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/shows/{id}/search', {
				params: { path: { id } }
			});
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The search could not be started.');
			}
			return data;
		},
		onMutate: () => {
			failure = '';
			searchSummary = '';
			return { generation: searchGeneration, showId: id };
		},
		onSuccess: async (data, _variables, context) => {
			if (!context || context.generation !== searchGeneration || context.showId !== id) return;
			searchSummary = searchSummaryText(data);
			await queryClient.invalidateQueries({ queryKey: ['queue'] });
		},
		onError: (error, _variables, context) => {
			if (!context || context.generation !== searchGeneration || context.showId !== id) return;
			failure = error.message;
		}
	}));

	// A new show starts with clean search state; results of the old show are ignored.
	$effect(() => {
		const current = id;
		if (searchShowId === current) return;
		untrack(() => {
			searchShowId = current;
			searchGeneration += 1;
			failure = '';
			searchSummary = '';
			searchTarget = null;
			searchOpen = false;
			searchMissing.reset();
		});
	});

	const searchProfiles = $derived(
		(show.data?.profiles ?? []).map((profile) => ({
			id: profile.qualityProfileId,
			name:
				allProfiles.data?.find((entry) => entry.id === profile.qualityProfileId)?.name ??
				`Profile ${profile.qualityProfileId}`
		}))
	);
</script>

<svelte:head>
	<title>{show.data?.title ?? 'Show'} · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<p class="text-sm"><a class="underline" href={resolve('shows')}>← TV shows</a></p>

	{#if !validId}
		<p role="alert" class="mt-4 text-destructive">This show was not found</p>
	{:else if show.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if show.isError}
		<p class="mt-4 text-destructive">{show.error.message}</p>
	{:else}
		{@const s = show.data}
		{@const poster = posterUrl(s.posterPath)}
		<div class="mt-4 flex flex-col gap-6 sm:flex-row">
			{#if poster}
				<img
					src={poster}
					alt={s.title}
					width="342"
					height="513"
					class="aspect-[2/3] w-48 shrink-0 self-start rounded-lg border object-cover"
				/>
			{/if}
			<div class="min-w-0 flex-1">
				<div class="flex flex-wrap items-start justify-between gap-2">
					<h1 class="text-2xl font-semibold">
						{s.title} <span class="font-normal text-muted-foreground">({s.year})</span>
					</h1>
					<div class="flex gap-2">
						{#if search}
							<Button
								size="sm"
								disabled={searchMissing.isPending}
								onclick={() => searchMissing.mutate()}
							>
								{searchMissing.isPending ? 'Searching…' : 'Search missing'}
							</Button>
						{/if}
						{#if edit}
							<Button variant="outline" size="sm" onclick={() => openFiles('rename')}>Rename</Button>
							<Button variant="outline" size="sm" onclick={() => openFiles('move')}>Move</Button>
						{/if}
						{#if remove}
							<Button variant="outline" size="sm" onclick={() => (deleteOpen = true)}>Delete</Button>
						{/if}
					</div>
				</div>
				{#if s.originalTitle && s.originalTitle !== s.title}
					<p class="text-sm text-muted-foreground">{s.originalTitle}</p>
				{/if}
				{#if failure}
					<p role="alert" class="mt-2 text-sm text-destructive">{failure}</p>
				{/if}
				{#if searchSummary}
					<p role="status" class="mt-2 text-sm text-muted-foreground">{searchSummary}</p>
				{/if}

				<dl class="mt-4 grid grid-cols-[auto_1fr] gap-x-6 gap-y-1 text-sm">
					<dt class="text-muted-foreground">Monitored</dt>
					<dd><ShowMonitoredSwitch show={s} onerror={(message) => (failure = message)} /></dd>
					<dt class="text-muted-foreground">Status</dt>
					<dd class="capitalize">{s.status}</dd>
					<dt class="text-muted-foreground">Network</dt>
					<dd>{s.network ?? '—'}</dd>
					<dt class="text-muted-foreground">Series type</dt>
					<dd>
						{#if edit}
							<Select.Root
								type="single"
								value={s.seriesType}
								onValueChange={(value) => {
									if (value && value !== s.seriesType) seriesType.mutate(value);
								}}
							>
								<Select.Trigger class="w-52" aria-label="Series type">
									{seriesTypeNames[s.seriesType] ?? s.seriesType}
								</Select.Trigger>
								<Select.Content>
									<Select.Group>
										{#each Object.entries(seriesTypeNames) as [value, label] (value)}
											<Select.Item {value} {label} />
										{/each}
									</Select.Group>
								</Select.Content>
							</Select.Root>
						{:else}
							<span class="capitalize">{s.seriesType}</span>
						{/if}
					</dd>
					<dt class="text-muted-foreground">Runtime</dt>
					<dd>{formatRuntime(s.runtime)}</dd>
					<dt class="text-muted-foreground">New items</dt>
					<dd>
						{#if edit}
							<Select.Root
								type="single"
								value={s.monitorNewItems}
								onValueChange={(value) => newItems.mutate(value)}
							>
								<Select.Trigger class="w-52" aria-label="Monitor new items">
									{monitorNewItemsNames[s.monitorNewItems] ?? s.monitorNewItems}
								</Select.Trigger>
								<Select.Content>
									<Select.Group>
										{#each Object.entries(monitorNewItemsNames) as [value, label] (value)}
											<Select.Item {value} {label} />
										{/each}
									</Select.Group>
								</Select.Content>
							</Select.Root>
						{:else}
							{monitorNewItemsNames[s.monitorNewItems] ?? s.monitorNewItems}
						{/if}
					</dd>
					<dt class="text-muted-foreground">Folder</dt>
					<dd class="break-all"><code>{s.folderName}</code></dd>
					<dt class="text-muted-foreground">Season folders</dt>
					<dd>
						{#if edit}
							<Switch
								aria-label="Season folders"
								checked={s.seasonFolder}
								onCheckedChange={(on) => seasonFolder.mutate(on)}
							/>
						{:else}
							{s.seasonFolder ? 'On' : 'Off'}
						{/if}
					</dd>
					<dt class="text-muted-foreground">Tags</dt>
					<dd class="flex flex-wrap gap-1">
						{#each s.tags as tagId (tagId)}
							<Badge variant="secondary">
								{allTags.data?.find((tag) => tag.id === tagId)?.label ?? `Tag ${tagId}`}
							</Badge>
						{:else}—{/each}
					</dd>
				</dl>
				{#if s.overview}
					<p class="mt-4 max-w-prose text-sm">{s.overview}</p>
				{/if}
			</div>
		</div>

		<h2 class="mt-8 text-lg font-semibold">Quality profiles</h2>
		<p class="text-sm text-muted-foreground">
			Each profile is searched and upgraded on its own. The primary profile is the one the
			Sonarr-compatible API shows.
		</p>
		{#if s.profiles.length === 0}
			<p class="mt-2 text-muted-foreground">No quality profiles.</p>
		{:else}
			<Table.Root class="mt-2">
				<Table.Header>
					<Table.Row>
						<Table.Head>Profile</Table.Head>
						{#if edit || remove}<Table.Head class="text-end">Actions</Table.Head>{/if}
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each s.profiles as profile (profile.id)}
						<Table.Row>
							<Table.Cell class="font-medium">
								{allProfiles.data?.find((p) => p.id === profile.qualityProfileId)?.name ??
									`Profile ${profile.qualityProfileId}`}
								{#if profile.isPrimary}<Badge variant="secondary" class="ms-2">Primary</Badge>{/if}
							</Table.Cell>
							{#if edit || remove}
								<Table.Cell class="space-x-2 text-end">
									{#if edit && !profile.isPrimary}
										<Button
											variant="outline"
											size="sm"
											disabled={makePrimary.isPending}
											onclick={() => makePrimary.mutate(profile.id)}
										>
											Make primary
										</Button>
									{/if}
									{#if remove}
										<Button
											variant="outline"
											size="sm"
											disabled={removeProfile.isPending || profile.isPrimary || s.profiles.length === 1}
											onclick={() => openRemoveProfile(profile)}
										>
											Remove
										</Button>
									{/if}
								</Table.Cell>
							{/if}
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
		{/if}
		{#if add && allProfiles.data && offered.length > 0}
			<div class="mt-3 flex flex-wrap items-end gap-2">
				<div class="grid gap-2">
					<Select.Root
						type="single"
						value={newProfileId === null ? '' : String(newProfileId)}
						onValueChange={(value) => (newProfileId = value ? Number(value) : null)}
					>
						<Select.Trigger class="w-52" aria-label="Quality profile to add">
							{offered.find((p) => p.id === newProfileId)?.name ?? 'Choose a profile'}
						</Select.Trigger>
						<Select.Content>
							<Select.Group>
								{#each offered as profile (profile.id)}
									<Select.Item value={String(profile.id)} label={profile.name} />
								{/each}
							</Select.Group>
						</Select.Content>
					</Select.Root>
				</div>
				<Button
					variant="outline"
					size="sm"
					disabled={newProfileId === null ||
						!offered.some((profile) => profile.id === newProfileId) ||
						addProfile.isPending}
					onclick={() => {
						if (
							newProfileId !== null &&
							offered.some((profile) => profile.id === newProfileId)
						) {
							addProfile.mutate(newProfileId);
						}
					}}
				>
					Add profile
				</Button>
			</div>
		{/if}
		{#if add && !canReadProfiles}
			<p class="mt-3 text-sm text-muted-foreground">
				Adding a profile needs the profiles:read permission.
			</p>
		{/if}

		<h2 class="mt-8 text-lg font-semibold">Seasons</h2>
		{#if files.isError}
			<p role="alert" class="mt-2 text-sm text-destructive">{files.error.message}</p>
		{/if}
		{#if regradeFailure}
			<p role="alert" class="mt-2 text-sm text-destructive">{regradeFailure}</p>
		{/if}
		{#if s.seasons.length === 0}
			<p class="mt-2 text-muted-foreground">No seasons listed.</p>
		{:else}
			<div class="mt-2 grid gap-2">
				{#each s.seasons as season (season.seasonNumber)}
					{@const open = openSeasons.has(season.seasonNumber)}
					<section class="rounded-lg border">
						<div class="flex items-center justify-between gap-2 px-4 py-3">
							<button
								type="button"
								class="flex min-w-0 flex-1 items-center gap-2 text-left"
								aria-expanded={open}
								onclick={() => toggleSeason(season.seasonNumber)}
							>
								<ChevronDownIcon class={`size-4 shrink-0 transition-transform ${open ? 'rotate-180' : ''}`} />
								<span class="font-medium">{seasonLabel(season.seasonNumber)}</span>
								<span class="text-sm text-muted-foreground">
									{monitoredEpisodes(season)} of {season.episodes.length} monitored
								</span>
							</button>
							<div class="flex items-center gap-2">
								{#if search}
									<Button
										variant="outline"
										size="sm"
										aria-label={`Search ${seasonLabel(season.seasonNumber)} releases`}
										onclick={() => openSeasonSearch(season.seasonNumber)}
									>
										Search
									</Button>
								{/if}
								<Switch
									size="sm"
									aria-label={`Monitor ${seasonLabel(season.seasonNumber)} of ${s.title}`}
									checked={season.monitored}
									disabled={!edit}
									onCheckedChange={(on) =>
										seasonToggle.mutate({ seasonNumber: season.seasonNumber, monitored: on })}
								/>
							</div>
						</div>
						{#if open}
							{#if season.episodes.length === 0}
								<p class="px-4 pb-3 text-sm text-muted-foreground">No episodes listed.</p>
							{:else}
								<Table.Root>
									<Table.Header>
										<Table.Row>
											<Table.Head>Episode</Table.Head>
											<Table.Head>Title</Table.Head>
											<Table.Head>File</Table.Head>
											<Table.Head>Air date</Table.Head>
											<Table.Head>Runtime</Table.Head>
											<Table.Head class="text-end">Monitored</Table.Head>
											{#if search}
												<Table.Head><span class="sr-only">Search</span></Table.Head>
											{/if}
										</Table.Row>
									</Table.Header>
									<Table.Body>
										{#each season.episodes as episode (episode.id)}
											{@const episodeFiles = filesForEpisode(files.data ?? [], episode.id)}
											<Table.Row>
												<Table.Cell class="whitespace-nowrap font-medium">
													{episodeCode(episode)}
												</Table.Cell>
												<Table.Cell>
													{episode.title}
													{#if episode.overview}
														<span class="line-clamp-2 text-xs text-muted-foreground">{episode.overview}</span>
													{/if}
												</Table.Cell>
												<Table.Cell class="min-w-56 max-w-sm whitespace-normal">
													{#if files.isPending}
														<span class="text-xs text-muted-foreground">Loading…</span>
													{:else if files.isError}
														<span class="text-xs text-destructive">Unavailable</span>
													{:else if episodeFiles.length === 0}
														<span class="text-muted-foreground">—</span>
													{:else}
														<div class="flex flex-col gap-3">
															{#each episodeFiles as file (file.id)}
																{@const missing = missingSubtitles(
																	languageProfile,
																	subtitles.data?.subtitles ?? [],
																	file.id
																)}
																<div class="flex flex-col gap-1">
																	<span class="break-all text-xs font-medium">{file.relativePath}</span>
																	<div class="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
																		{#if edit}
																			<Select.Root
																				type="single"
																				value={String(file.qualityId)}
																				onValueChange={(value) => {
																					if (value && Number(value) !== file.qualityId) {
																						regradeFile.mutate({ fileId: file.id, qualityId: Number(value) });
																					}
																				}}
																			>
																				<Select.Trigger
																					class="h-7 w-40"
																					disabled={regradeFile.isPending}
																					aria-label={`Quality of ${file.relativePath}`}
																				>
																					{qualityName(file.qualityId)}
																				</Select.Trigger>
																				<Select.Content>
																					<Select.Group>
																						{#each qualityOptions(file.qualityId) as qualityId (qualityId)}
																							<Select.Item
																								value={String(qualityId)}
																								label={qualityName(qualityId)}
																							/>
																						{/each}
																					</Select.Group>
																				</Select.Content>
																			</Select.Root>
																		{:else}
																			<Badge variant="outline" class="text-xs">
																				{qualityName(file.qualityId)}
																			</Badge>
																		{/if}
																		<span>{formatBytes(file.size)}</span>
																		{#if !file.managed}
																			<Badge variant="secondary" class="text-xs">Unmanaged</Badge>
																		{/if}
																		{#if file.languages.length > 0}
																			<span>{file.languages.join(', ')}</span>
																		{/if}
																	</div>
																	{#if missing.length > 0}
																		<div class="flex flex-wrap items-center gap-1">
																			<span class="text-xs text-muted-foreground">
																				Missing subtitles:
																			</span>
																			{#each missing as item (`${item.language}|${item.kind}`)}
																				<Badge variant="destructive" class="text-xs">
																					{itemLabel(item)}
																				</Badge>
																			{/each}
																		</div>
																	{/if}
																	{#if remove}
																		<Button
																			variant="outline"
																			size="sm"
																			onclick={() => openRemoveFile(file)}
																		>
																			Delete file
																		</Button>
																	{/if}
																</div>
															{/each}
														</div>
													{/if}
												</Table.Cell>
												<Table.Cell class="whitespace-nowrap">{formatDate(episode.airDate)}</Table.Cell>
												<Table.Cell class="whitespace-nowrap">{formatRuntime(episode.runtime)}</Table.Cell>
												<Table.Cell class="text-end">
													<Switch
														size="sm"
														aria-label={`Monitor ${episodeCode(episode)} ${episode.title}`}
														checked={episode.monitored}
														disabled={!edit}
														onCheckedChange={(on) =>
															episodeToggle.mutate({ episodeId: episode.id, monitored: on })}
													/>
												</Table.Cell>
												{#if search}
													<Table.Cell class="text-end">
														<Button
															variant="outline"
															size="sm"
															aria-label={`Search ${episodeCode(episode)} releases`}
															onclick={() => openEpisodeSearch(episode)}
														>
															Search
														</Button>
													</Table.Cell>
												{/if}
											</Table.Row>
										{/each}
									</Table.Body>
								</Table.Root>
							{/if}
						{/if}
					</section>
				{/each}
			</div>
		{/if}
		<TitleSubtitles kind="show" id={id} files={files.data ?? []} />
		{#if edit}
			<TitleFilesDialog
				bind:open={filesOpen}
				mode={filesMode}
				kind="show"
				id={id}
				title={s.title}
				rootFolderId={s.rootFolderId}
			/>
		{/if}
		{#if remove}
			<ShowDeleteDialog bind:open={deleteOpen} show={s} />
		{/if}
		{#if search && searchTarget}
			<TvSearchDialog
				bind:open={searchOpen}
				show={s}
				target={searchTarget}
				profileNames={searchProfiles}
			/>
		{/if}
	{/if}

	<AlertDialog.Root
		open={removingProfile !== null}
		onOpenChange={(open) => {
			if (open || removeProfile.isPending) return;
			removingProfile = null;
			profileFailure = '';
		}}
	>
		<AlertDialog.Content
			onEscapeKeydown={(event) => {
				if (removeProfile.isPending) event.preventDefault();
			}}
		>
			<AlertDialog.Header>
				<AlertDialog.Title>Remove {removingProfile?.name} from this show?</AlertDialog.Title>
				<AlertDialog.Description>
					The show stops searching for episodes with this profile. Its episode files stay in the
					library as unmanaged files.
				</AlertDialog.Description>
			</AlertDialog.Header>
			{#if profileFailure}
				<p role="alert" class="text-sm text-destructive">{profileFailure}</p>
			{/if}
			<AlertDialog.Footer>
				<AlertDialog.Cancel disabled={removeProfile.isPending}>Cancel</AlertDialog.Cancel>
				<AlertDialog.Action
					disabled={removeProfile.isPending || !removingProfile}
					onclick={(event) => {
						// Stay open until the request answers, so a failure is visible.
						event.preventDefault();
						if (removingProfile && !removeProfile.isPending) {
							removeProfile.mutate(removingProfile.id);
						}
					}}
				>
					Remove
				</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>

	<AlertDialog.Root
		open={removingFile !== null}
		onOpenChange={(open) => !open && (removingFile = null)}
	>
		<AlertDialog.Content
			onEscapeKeydown={(event) => {
				if (deleteFile.isPending) event.preventDefault();
			}}
		>
			<AlertDialog.Header>
				<AlertDialog.Title>Delete this episode file?</AlertDialog.Title>
				<AlertDialog.Description>
					The file <code class="break-all">{removingFile?.relativePath ?? ''}</code> is discarded.
					It moves to the recycle bin when one is set and is erased when one is not. Its
					subtitles are deleted with it.
					{#if removingFile && removingFile.episodeIds.length > 1}
						It covers {removingFile.episodeIds.length} episodes and is deleted once for all of
						them.
					{/if}
					This cannot be undone.
				</AlertDialog.Description>
			</AlertDialog.Header>
			{#if fileFailure}
				<p role="alert" class="text-sm text-destructive">{fileFailure}</p>
			{/if}
			<AlertDialog.Footer>
				<AlertDialog.Cancel disabled={deleteFile.isPending}>Cancel</AlertDialog.Cancel>
				<AlertDialog.Action
					disabled={deleteFile.isPending || !removingFile}
					onclick={(event) => {
						// Stay open until the request answers, so a failure is visible.
						event.preventDefault();
						if (removingFile && !deleteFile.isPending) deleteFile.mutate(removingFile.id);
					}}
				>
					Delete
				</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>
{/if}
