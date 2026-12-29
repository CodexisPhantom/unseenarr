<script lang="ts">
	import { page } from '$app/state';
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import MonitoredSwitch from '#lib/components/monitored-switch.svelte';
	import MovieDeleteDialog from '#lib/components/movie-delete-dialog.svelte';
	import MovieEditDialog from '#lib/components/movie-edit-dialog.svelte';
	import MovieSearchDialog from '#lib/components/movie-search-dialog.svelte';
	import TitleSubtitles from '#lib/components/title-subtitles.svelte';
	import TitleFilesDialog from '#lib/components/title-files-dialog.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		availabilityNames,
		formatDate,
		formatRuntime,
		posterUrl,
		profileState,
		unattachedMovieProfiles,
		type Movie,
		type MovieFile
	} from '#lib/library.js';
	import { qualityName } from '#lib/profiles.js';
	import {
		downloadBadgeLabel,
		downloadsForMovie,
		stateBadgeVariant
	} from '#lib/queue.js';
	import { formatBytes } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';

	const id = $derived(Number(page.params.id));
	const read = $derived(session.can('library:read'));
	const edit = $derived(session.can('library:edit'));
	const add = $derived(session.can('library:add'));
	const remove = $derived(session.can('library:delete'));
	const search = $derived(session.can('search:run'));
	const canReadQueue = $derived(session.can('queue:read'));
	const canReadProfiles = $derived(session.can('profiles:read'));

	const movie = createQuery(() => ({
		queryKey: ['movie', id],
		enabled: read && Number.isInteger(id),
		retry: false,
		queryFn: async () => {
			const { data, error, response } = await api.GET('/api/v1/movies/{id}', {
				params: { path: { id } }
			});
			if (!data) {
				throw new Error(
					response.status === 404 ? 'This movie is not in the library.' : (error?.detail ?? 'The movie could not be loaded.')
				);
			}
			return data;
		}
	}));
	const files = createQuery(() => ({
		queryKey: ['movie', id, 'files'],
		enabled: read && movie.isSuccess,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/movies/{id}/files', {
				params: { path: { id } }
			});
			if (!data) throw new Error(error?.detail ?? 'The files could not be loaded.');
			return data;
		}
	}));
	const tags = createQuery(() => ({
		queryKey: ['tags'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/tags');
			if (!data) throw new Error(error?.detail ?? 'The tags could not be loaded.');
			return data;
		}
	}));
	const profiles = createQuery(() => ({
		queryKey: ['quality-profiles'],
		enabled: canReadProfiles,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/quality-profiles');
			if (!data) throw new Error(error?.detail ?? 'The profiles could not be loaded.');
			return data;
		}
	}));
	const collections = createQuery(() => ({
		queryKey: ['collections'],
		enabled: read && movie.data?.collectionId != null,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/collections');
			if (!data) throw new Error(error?.detail ?? 'The collections could not be loaded.');
			return data;
		}
	}));
	const queue = createQuery(() => ({
		queryKey: ['queue'],
		enabled: canReadQueue && Number.isInteger(id),
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/queue');
			if (!data) throw new Error(error?.detail ?? 'The activity queue could not be loaded.');
			return data;
		}
	}));

	const queryClient = useQueryClient();
	const makePrimary = createMutation(() => ({
		mutationFn: async (pid: number) => {
			const { data, error } = await api.POST('/api/v1/movies/{id}/profiles/{pid}/primary', {
				params: { path: { id, pid } }
			});
			if (!data)
				throw new Error(error?.detail ?? error?.title ?? 'The movie could not be updated.');
			return data;
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['movie', id] });
		},
		onError: (error) => (failure = error.message)
	}));

	const addProfile = createMutation(() => ({
		mutationFn: async (qualityProfileId: number) => {
			const { data, error } = await api.POST('/api/v1/movies/{id}/profiles', {
				params: { path: { id } },
				body: { qualityProfileId }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The profile could not be added.');
			return data;
		},
		onMutate: () => (failure = ''),
		onSuccess: (data) => {
			newProfileId = null;
			queryClient.setQueryData<Movie>(['movie', id], data);
			void queryClient.invalidateQueries({ queryKey: ['movies'] });
		},
		onError: (error) => (failure = error.message)
	}));

	const removeProfile = createMutation(() => ({
		mutationFn: async (pid: number) => {
			const { error } = await api.DELETE('/api/v1/movies/{id}/profiles/{pid}', {
				params: { path: { id, pid } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onMutate: () => (profileFailure = ''),
		onSuccess: () => {
			removingProfile = null;
			profileFailure = '';
			void queryClient.invalidateQueries({ queryKey: ['movie', id] });
			void queryClient.invalidateQueries({ queryKey: ['movie', id, 'files'] });
			void queryClient.invalidateQueries({ queryKey: ['movies'] });
		},
		onError: (error) => (profileFailure = error.message)
	}));

	const deleteFile = createMutation(() => ({
		mutationFn: async (fid: number) => {
			const { error } = await api.DELETE('/api/v1/movies/{id}/files/{fid}', {
				params: { path: { id, fid } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: () => {
			removingFile = null;
			fileFailure = '';
			void queryClient.invalidateQueries({ queryKey: ['movie', id, 'files'] });
			void queryClient.invalidateQueries({ queryKey: ['movie', id] });
			void queryClient.invalidateQueries({ queryKey: ['movie', id, 'subtitles'] });
			void queryClient.invalidateQueries({ queryKey: ['movies'] });
		},
		onError: (error) => (fileFailure = error.message)
	}));

	const searchNow = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/movies/{id}/search', {
				params: { path: { id } }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The search could not be started.');
			return data;
		},
		onMutate: () => {
			failure = '';
			searchStatus = '';
		},
		onSuccess: (data) => {
			searchStatus = `Searched ${data.searched} ${data.searched === 1 ? 'profile' : 'profiles'} and grabbed ${data.grabbed} ${data.grabbed === 1 ? 'release' : 'releases'}.`;
			void queryClient.invalidateQueries({ queryKey: ['queue'] });
			void queryClient.invalidateQueries({ queryKey: ['movie', id] });
		},
		onError: (error) => (failure = error.message)
	}));

	let editOpen = $state(false);
	let deleteOpen = $state(false);
	let searchOpen = $state(false);
	let filesOpen = $state(false);
	let filesMode = $state<'rename' | 'move'>('rename');
	let failure = $state('');
	let profileFailure = $state('');
	let newProfileId = $state<number | null>(null);
	let removingProfile = $state<{ id: number; name: string } | null>(null);
	let removingFile = $state<MovieFile | null>(null);
	let fileFailure = $state('');
	let searchStatus = $state('');
	let currentMovieId = $state<number | null>(null);

	$effect(() => {
		if (currentMovieId === id) return;
		currentMovieId = id;
		newProfileId = null;
		searchStatus = '';
		failure = '';
		profileFailure = '';
		fileFailure = '';
		removingProfile = null;
		removingFile = null;
	});

	function openFiles(mode: 'rename' | 'move') {
		filesMode = mode;
		filesOpen = true;
	}

	function openRemoveProfile(profile: { id: number; qualityProfileId: number }) {
		profileFailure = '';
		removingProfile = { id: profile.id, name: profileName(profile.qualityProfileId) };
	}

	function openRemoveFile(file: MovieFile) {
		fileFailure = '';
		removingFile = file;
	}

	function collectionTitle(collectionId: number): string {
		return (
			collections.data?.find((collection) => collection.id === collectionId)?.title ??
			'View collection'
		);
	}

	function profileName(qualityProfileId: number): string {
		return (
			profiles.data?.find((profile) => profile.id === qualityProfileId)?.name ??
			`Profile ${qualityProfileId}`
		);
	}

	const tagLabels = $derived(
		(movie.data?.tags ?? []).map((tagId) => tags.data?.find((tag) => tag.id === tagId)?.label ?? `#${tagId}`)
	);
	const offered = $derived(
		movie.data ? unattachedMovieProfiles(profiles.data ?? [], movie.data) : []
	);
	const unmanaged = $derived((files.data ?? []).filter((file) => !file.managed));
	const activeDownloads = $derived(downloadsForMovie(queue.data ?? [], id));
	const fileOf = (fileId: number | null | undefined) => files.data?.find((file) => file.id === fileId);
	const downloadOf = (movieProfileId: number) =>
		activeDownloads.find((item) => item.movieProfileId === movieProfileId);
</script>

<svelte:head>
	<title>{movie.data?.title ?? 'Movie'} · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<p class="text-sm"><a class="underline" href={resolve('library')}>← Library</a></p>

	{#if movie.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if movie.isError}
		<p class="mt-4 text-destructive">{movie.error.message}</p>
	{:else}
		{@const m = movie.data}
		{@const poster = posterUrl(m.posterPath)}
		<div class="mt-4 flex flex-col gap-6 sm:flex-row">
			{#if poster}
				<img
					src={poster}
					alt={m.title}
					width="342"
					height="513"
					class="aspect-[2/3] w-48 shrink-0 self-start rounded-lg border object-cover"
				/>
			{/if}
			<div class="min-w-0 flex-1">
				<div class="flex flex-wrap items-start justify-between gap-2">
					<div class="flex flex-wrap items-center gap-2">
						<h1 class="text-2xl font-semibold">
							{m.title} <span class="font-normal text-muted-foreground">({m.year})</span>
						</h1>
						{#each activeDownloads as download (download.id)}
							<a href={resolve('activity')} title={download.releaseTitle}>
								<Badge variant={stateBadgeVariant(download.state)}>
									{downloadBadgeLabel(download)}
								</Badge>
							</a>
						{/each}
					</div>
					<div class="flex gap-2">
						{#if search}
							<Button size="sm" onclick={() => (searchOpen = true)}>Search</Button>
							<Button
								variant="outline"
								size="sm"
								disabled={searchNow.isPending}
								onclick={() => searchNow.mutate()}
							>
								{searchNow.isPending ? 'Searching…' : 'Search now'}
							</Button>
						{/if}
						{#if edit}
							<Button variant="outline" size="sm" onclick={() => openFiles('rename')}>Rename</Button>
							<Button variant="outline" size="sm" onclick={() => openFiles('move')}>Move</Button>
							<Button variant="outline" size="sm" onclick={() => (editOpen = true)}>Edit</Button>
						{/if}
						{#if remove}
							<Button variant="outline" size="sm" onclick={() => (deleteOpen = true)}>Delete</Button>
						{/if}
					</div>
				</div>
				{#if m.originalTitle && m.originalTitle !== m.title}
					<p class="text-sm text-muted-foreground">{m.originalTitle}</p>
				{/if}
				{#if failure}
					<p role="alert" class="mt-2 text-sm text-destructive">{failure}</p>
				{/if}
				{#if searchStatus}
					<p role="status" class="mt-2 text-sm text-muted-foreground">{searchStatus}</p>
				{/if}

				<dl class="mt-4 grid grid-cols-[auto_1fr] gap-x-6 gap-y-1 text-sm">
					<dt class="text-muted-foreground">Monitored</dt>
					<dd><MonitoredSwitch movie={m} onerror={(message) => (failure = message)} /></dd>
					<dt class="text-muted-foreground">Status</dt>
					<dd class="capitalize">{m.status}</dd>
					{#if m.collectionId != null}
						<dt class="text-muted-foreground">Collection</dt>
						<dd>
							<a
								class="underline underline-offset-4"
								href={resolve('/(app)/collections/[id]', { id: String(m.collectionId) })}
							>
								{collectionTitle(m.collectionId)}
							</a>
						</dd>
					{/if}
					<dt class="text-muted-foreground">Minimum availability</dt>
					<dd>{availabilityNames[m.minimumAvailability] ?? m.minimumAvailability}</dd>
					<dt class="text-muted-foreground">Runtime</dt>
					<dd>{formatRuntime(m.runtime)}</dd>
					<dt class="text-muted-foreground">In cinemas</dt>
					<dd>{formatDate(m.inCinemas)}</dd>
					<dt class="text-muted-foreground">Digital release</dt>
					<dd>{formatDate(m.digitalRelease)}</dd>
					<dt class="text-muted-foreground">Physical release</dt>
					<dd>{formatDate(m.physicalRelease)}</dd>
					<dt class="text-muted-foreground">Folder</dt>
					<dd class="break-all"><code>{m.folderName}</code></dd>
					<dt class="text-muted-foreground">Tags</dt>
					<dd class="space-x-1">
						{#each tagLabels as label (label)}<Badge variant="secondary">{label}</Badge>{:else}—{/each}
					</dd>
				</dl>
				{#if m.overview}
					<p class="mt-4 max-w-prose text-sm">{m.overview}</p>
				{/if}
			</div>
		</div>

		<h2 class="mt-8 text-lg font-semibold">Quality profiles</h2>
		<Table.Root class="mt-2">
			<Table.Header>
				<Table.Row>
					<Table.Head>Profile</Table.Head>
					<Table.Head>State</Table.Head>
					<Table.Head>File</Table.Head>
					<Table.Head>Quality</Table.Head>
					<Table.Head class="text-end">Size</Table.Head>
					{#if (edit && m.profiles.length > 1) || remove}<Table.Head class="text-end">Actions</Table.Head>{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each m.profiles as profile (profile.id)}
					{@const file = fileOf(profile.fileId)}
					{@const activeDownload = downloadOf(profile.id)}
					<Table.Row>
						<Table.Cell class="font-medium">
							{profileName(profile.qualityProfileId)}
							{#if profile.isPrimary}<Badge variant="secondary">Primary</Badge>{/if}
						</Table.Cell>
						<Table.Cell>
							{#if activeDownload}
								<a href={resolve('activity')}>
									<Badge variant={stateBadgeVariant(activeDownload.state)}>
										{downloadBadgeLabel(activeDownload)}
									</Badge>
								</a>
							{:else}
								{profileState(profile, m.monitored)}
							{/if}
						</Table.Cell>
						<Table.Cell class="break-all">{file?.relativePath ?? '—'}</Table.Cell>
						<Table.Cell>{file ? qualityName(file.qualityId) : '—'}</Table.Cell>
						<Table.Cell class="text-end">{file ? formatBytes(file.size) : '—'}</Table.Cell>
						{#if (edit && m.profiles.length > 1) || remove}
							<Table.Cell class="text-end">
								<div class="flex flex-wrap justify-end gap-2">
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
									{#if remove && file}
										<Button
											variant="outline"
											size="sm"
											disabled={deleteFile.isPending}
											onclick={() => openRemoveFile(file)}
										>
											Delete file
										</Button>
									{/if}
									{#if remove}
										<Button
											variant="outline"
											size="sm"
											disabled={removeProfile.isPending || profile.isPrimary || m.profiles.length === 1}
											onclick={() => openRemoveProfile(profile)}
										>
											Remove
										</Button>
									{/if}
								</div>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
		{#if add && profiles.data && offered.length > 0}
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

		{#if files.isError}
			<p class="mt-2 text-sm text-destructive">{files.error.message}</p>
		{/if}

		{#if unmanaged.length > 0}
			<h2 class="mt-8 text-lg font-semibold">Unmanaged files</h2>
			<p class="text-sm text-muted-foreground">
				These files belong to no profile. Unseenarr does not upgrade or move these files automatically.
			</p>
			<Table.Root class="mt-2">
				<Table.Header>
					<Table.Row>
						<Table.Head>File</Table.Head>
						<Table.Head>Quality</Table.Head>
						<Table.Head class="text-end">Size</Table.Head>
						{#if remove}<Table.Head class="text-end">Actions</Table.Head>{/if}
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each unmanaged as file (file.id)}
						<Table.Row>
							<Table.Cell class="break-all">{file.relativePath}</Table.Cell>
							<Table.Cell>{qualityName(file.qualityId)}</Table.Cell>
							<Table.Cell class="text-end">{formatBytes(file.size)}</Table.Cell>
							{#if remove}
								<Table.Cell class="text-end">
									<Button
										variant="outline"
										size="sm"
										disabled={deleteFile.isPending}
										onclick={() => openRemoveFile(file)}
									>
										Delete file
									</Button>
								</Table.Cell>
							{/if}
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
		{/if}

		{#key id}
			<TitleSubtitles kind="movie" id={id} files={files.data ?? []} />
		{/key}

		{#if search}
			<MovieSearchDialog
				bind:open={searchOpen}
				movie={m}
				profileNames={m.profiles.map((profile) => ({
					id: profile.id,
					name: profileName(profile.qualityProfileId)
				}))}
			/>
		{/if}
		{#if edit}
			<TitleFilesDialog
				bind:open={filesOpen}
				mode={filesMode}
				kind="movie"
				id={id}
				title={m.title}
				rootFolderId={m.rootFolderId}
			/>
			<MovieEditDialog
				bind:open={editOpen}
				movie={m}
				tags={tags.data ?? []}
				profileNames={m.profiles.map((profile) => ({
					id: profile.id,
					name: profileName(profile.qualityProfileId)
				}))}
			/>
		{/if}
		{#if remove}
			<MovieDeleteDialog bind:open={deleteOpen} movie={m} />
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
				<AlertDialog.Title>Remove {removingProfile?.name} from this movie?</AlertDialog.Title>
				<AlertDialog.Description>
					The movie stops searching with this profile. Any file for it stays in the library as an
					unmanaged file.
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
				<AlertDialog.Title>Delete this movie file?</AlertDialog.Title>
				<AlertDialog.Description>
					The file <code class="break-all">{removingFile?.relativePath ?? ''}</code> is discarded.
					It moves to the recycle bin when one is set and is erased when one is not. Its
					subtitles are deleted with it. This cannot be undone.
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
