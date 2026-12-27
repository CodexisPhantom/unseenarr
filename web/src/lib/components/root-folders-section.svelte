<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { z } from 'zod';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import type { components } from '#lib/api/schema.js';
	import FolderBrowserDialog from '#lib/components/folder-browser-dialog.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { applyError, fieldErrorsFromIssues, problemError } from '#lib/problem-errors.js';
	import { formatBytes, mediaKindLabel } from '#lib/root-folders.js';
	import { session } from '#lib/session.svelte.js';

	type RootFolder = components['schemas']['RootFolder'];
	type RescanSummary = components['schemas']['RescanSummary'];

	const manage = $derived(session.can('settings:manage'));

	const folders = createQuery(() => ({
		queryKey: ['root-folders'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/root-folders');
			if (!data) throw new Error(error?.detail ?? 'The root folders could not be loaded.');
			return data;
		}
	}));
	const libraries = createQuery(() => ({
		queryKey: ['libraries'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/libraries');
			if (!data) throw new Error(error?.detail ?? 'The libraries could not be loaded.');
			return data;
		}
	}));

	let path = $state('');
	let mediaKind = $state('movie');
	let selectedLibraryId = $state<number | null>(null);
	let browsing = $state(false);
	let removing = $state<RootFolder | null>(null);
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});
	let rescanning = $state<number | null>(null);
	let rescanResults = $state<Record<number, RescanSummary>>({});
	let rescanErrors = $state<Record<number, string>>({});

	const canRescan = (folder: RootFolder) =>
		folder.mediaKind === 'movie' && session.canInLibrary('import:run', folder.libraryId);
	const showActions = $derived(manage || (folders.data ?? []).some(canRescan));

	function rescanSummaryText(summary: RescanSummary): string {
		return `Movies: ${summary.moviesScanned} scanned, ${summary.moviesSkipped} skipped. Files: ${summary.filesRemoved} removed, ${summary.filesUpdated} updated, ${summary.filesAdded} added, ${summary.filesMatched} matched.`;
	}

	const pathSchema = z.object({
		path: z.string().trim().min(1, 'Enter a folder path')
	});

	function checkedPath(): boolean {
		const checked = pathSchema.safeParse({ path });
		fieldErrors = checked.success ? {} : fieldErrorsFromIssues(checked.error.issues);
		failure = '';
		return checked.success;
	}

	function showError(error: Error) {
		const applied = applyError(error, { fields: ['path', 'mediaKind', 'libraryId'] });
		fieldErrors = applied.fields;
		failure = applied.formError;
	}

	const effectiveLibraryId = $derived(selectedLibraryId ?? libraries.data?.[0]?.id ?? null);
	const libraryName = (id: number) =>
		libraries.data?.find((library) => library.id === id)?.name ?? `Library #${id}`;

	const queryClient = useQueryClient();
	const invalidate = () =>
		Promise.all([
			queryClient.invalidateQueries({ queryKey: ['root-folders'] }),
			queryClient.invalidateQueries({ queryKey: ['libraries'] })
		]);

	const add = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.POST('/api/v1/root-folders', {
				body: {
					path,
					mediaKind,
					...(effectiveLibraryId !== null ? { libraryId: effectiveLibraryId } : {})
				}
			});
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
			path = '';
		},
		onError: showError,
		onSettled: () => invalidate()
	}));
	const moveLibrary = createMutation(() => ({
		mutationFn: async ({ folderId, libraryId }: { folderId: number; libraryId: number }) => {
			const { error } = await api.PATCH('/api/v1/root-folders/{id}', {
				params: { path: { id: folderId } },
				body: { libraryId }
			});
			if (error) throw problemError(error);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => {
			fieldErrors = {};
			failure = applyError(error).formError;
		},
		onSettled: () => invalidate()
	}));
	const remove = createMutation(() => ({
		mutationFn: async (folder: RootFolder) => {
			const { error } = await api.DELETE('/api/v1/root-folders/{id}', {
				params: { path: { id: folder.id } }
			});
			if (error) throw problemError(error);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => {
			fieldErrors = {};
			failure = applyError(error).formError;
		},
		onSettled: () => invalidate()
	}));
	const rescan = createMutation(() => ({
		mutationFn: async (folder: RootFolder) => {
			const { data, error } = await api.POST('/api/v1/library/rescan', {
				body: { rootFolderId: folder.id }
			});
			if (!data) throw problemError(error, 'The rescan failed.');
			return { folder, summary: data };
		},
		onMutate: (folder) => {
			rescanning = folder.id;
			delete rescanResults[folder.id];
			delete rescanErrors[folder.id];
		},
		onSuccess: ({ folder, summary }) => {
			rescanResults[folder.id] = summary;
		},
		onError: (error, folder) => {
			rescanErrors[folder.id] = applyError(error).formError;
		},
		onSettled: (_data, _error, folder) => {
			if (rescanning === folder.id) rescanning = null;
			void Promise.all([
				queryClient.invalidateQueries({ queryKey: ['movies'] }),
				queryClient.invalidateQueries({ queryKey: ['movie'] }),
				queryClient.invalidateQueries({ queryKey: ['root-folders'] })
			]);
		}
	}));
</script>

<section aria-labelledby="root-folders-title">
	<h2 id="root-folders-title" class="text-lg font-semibold">Root folders</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		Movies and TV shows live in root folders, one kind per folder. Use the same paths as in
		Radarr or Sonarr to adopt an existing library. Rescan checks a movie root folder for files
		added, changed or removed outside Unseenarr. Removing a root folder never touches the files
		on disk.
	</p>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if folders.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if folders.isError}
		<p class="mt-4 text-destructive">{folders.error.message}</p>
	{:else if folders.data.length === 0}
		<p class="mt-4 text-muted-foreground">No root folder yet.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Path</Table.Head>
					<Table.Head>Kind</Table.Head>
					<Table.Head>Library</Table.Head>
					<Table.Head>Free space</Table.Head>
					<Table.Head>Unmapped folders</Table.Head>
					{#if showActions}<Table.Head class="text-end">Actions</Table.Head>{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each folders.data as folder (folder.id)}
					<Table.Row>
						<Table.Cell class="font-mono text-xs">
							{folder.path}
							{#if !folder.accessible}
								<Badge variant="destructive" class="ms-2">Not accessible</Badge>
							{/if}
							{#if rescanning === folder.id}
								<p role="status" class="mt-1 whitespace-normal font-sans text-muted-foreground">
									Rescanning files on disk…
								</p>
							{:else if rescanErrors[folder.id]}
								<p role="alert" class="mt-1 whitespace-normal font-sans text-destructive">
									{folder.path}: {rescanErrors[folder.id]}
								</p>
							{:else if rescanResults[folder.id]}
								<p role="status" class="mt-1 whitespace-normal font-sans text-muted-foreground">
									{rescanSummaryText(rescanResults[folder.id])}
								</p>
							{/if}
						</Table.Cell>
						<Table.Cell>{mediaKindLabel(folder.mediaKind)}</Table.Cell>
						<Table.Cell>
							{#if manage && (libraries.data?.length ?? 0) > 1}
								<Select.Root
									type="single"
									value={String(folder.libraryId)}
									onValueChange={(value) => {
										const nextId = Number(value);
										if (nextId !== folder.libraryId) {
											moveLibrary.mutate({ folderId: folder.id, libraryId: nextId });
										}
									}}
								>
									<Select.Trigger class="h-8 w-40" aria-label="Library for {folder.path}">
										{libraryName(folder.libraryId)}
									</Select.Trigger>
									<Select.Content>
										{#each libraries.data ?? [] as library (library.id)}
											<Select.Item value={String(library.id)} label={library.name} />
										{/each}
									</Select.Content>
								</Select.Root>
							{:else}
								{libraryName(folder.libraryId)}
							{/if}
						</Table.Cell>
						<Table.Cell>{formatBytes(folder.freeSpace)}</Table.Cell>
						<Table.Cell title={folder.unmappedFolders.join('\n')}>
							{folder.unmappedFolders.length}
						</Table.Cell>
						{#if showActions}
							<Table.Cell class="text-end">
								<div class="flex justify-end gap-2">
									{#if canRescan(folder)}
										<Button
											variant="outline"
											size="sm"
											disabled={rescanning !== null}
											aria-label={rescanning === folder.id
												? `Rescanning… ${folder.path}`
												: `Rescan ${folder.path}`}
											onclick={() => rescan.mutate(folder)}
										>
											{rescanning === folder.id ? 'Rescanning…' : 'Rescan'}
										</Button>
									{/if}
									{#if manage}
										<Button variant="outline" size="sm" onclick={() => (removing = folder)}>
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
	{/if}

	{#if manage}
		<form
			class="mt-4 grid max-w-xl gap-2"
			onsubmit={(event) => {
				event.preventDefault();
				if (checkedPath()) add.mutate();
			}}
		>
			<Label for="root-folder-path">Add a root folder</Label>
			<div class="flex flex-wrap gap-2">
				<Input
					id="root-folder-path"
					required
					placeholder="/data/media/movies"
					class="min-w-56 flex-1 font-mono"
					bind:value={path}
				/>
				<Select.Root type="single" bind:value={mediaKind}>
					<Select.Trigger class="w-36" aria-label="Kind for new root folder">
						{mediaKindLabel(mediaKind)}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="movie" label="Movies" />
						<Select.Item value="show" label="TV shows" />
					</Select.Content>
				</Select.Root>
				{#if (libraries.data?.length ?? 0) > 1}
					<Select.Root
						type="single"
						value={effectiveLibraryId === null ? '' : String(effectiveLibraryId)}
						onValueChange={(value) => (selectedLibraryId = Number(value))}
					>
						<Select.Trigger class="w-40" aria-label="Library for new root folder">
							{effectiveLibraryId !== null ? libraryName(effectiveLibraryId) : 'Choose library'}
						</Select.Trigger>
						<Select.Content>
							{#each libraries.data ?? [] as library (library.id)}
								<Select.Item value={String(library.id)} label={library.name} />
							{/each}
						</Select.Content>
					</Select.Root>
				{/if}
				<Button type="button" variant="outline" onclick={() => (browsing = true)}>Browse</Button>
				<Button type="submit" disabled={add.isPending}>Add</Button>
			</div>
			<FieldError message={fieldErrors.path} />
			<FieldError message={fieldErrors.mediaKind} />
			<FieldError message={fieldErrors.libraryId} />
			<p class="text-xs text-muted-foreground">
				The folder must exist, Unseenarr must be able to write to it, and it must not lie inside
				another root folder.
			</p>
		</form>
		<FolderBrowserDialog bind:open={browsing} start={path} onselect={(chosen) => (path = chosen)} />
	{/if}
</section>

<AlertDialog.Root open={removing !== null} onOpenChange={(open) => !open && (removing = null)}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>Remove this root folder?</AlertDialog.Title>
			<AlertDialog.Description>
				<code class="break-all">{removing?.path}</code> is no longer used for new movies. The files on
				disk stay. A root folder that holds movies cannot be removed.
			</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
			<AlertDialog.Action
				onclick={() => {
					if (removing) remove.mutate(removing);
					removing = null;
				}}
			>
				Remove
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
