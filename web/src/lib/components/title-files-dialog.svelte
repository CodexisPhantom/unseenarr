<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { changeCountLabel, pathKindLabel, type FileChanges } from '#lib/organize.js';
	import { problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		mode,
		kind,
		id,
		title,
		rootFolderId
	}: {
		open: boolean;
		mode: 'rename' | 'move';
		kind: 'movie' | 'show';
		id: number;
		title: string;
		rootFolderId: number;
	} = $props();

	let chosenRootId = $state<number | null>(null);
	let failure = $state('');

	// Start from a clean state each time the dialog opens.
	$effect(() => {
		if (!open) return;
		chosenRootId = null;
		failure = '';
	});

	const queryClient = useQueryClient();

	const moveTargets = createQuery(() => ({
		queryKey: ['move-targets', kind],
		enabled: open && mode === 'move',
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/root-folders/move-targets', {
				params: { query: { mediaKind: kind } }
			});
			if (!data) throw new Error(error?.detail ?? error?.title ?? 'The root folders could not be loaded.');
			return data;
		}
	}));

	const choices = $derived((moveTargets.data ?? []).filter((folder) => folder.id !== rootFolderId));
	const selectedRootId = $derived.by(() => {
		if (mode !== 'move') return null;
		const options = choices;
		if (chosenRootId !== null && options.some((folder) => folder.id === chosenRootId)) {
			return chosenRootId;
		}
		return options[0]?.id ?? null;
	});

	async function fetchPreview(): Promise<FileChanges> {
		if (mode === 'rename') {
			if (kind === 'movie') {
				const { data, error } = await api.POST('/api/v1/movies/{id}/rename', {
					params: { path: { id } },
					body: { dryRun: true }
				});
				if (!data) throw problemError(error, 'The preview failed.');
				return data;
			}
			const { data, error } = await api.POST('/api/v1/shows/{id}/rename', {
				params: { path: { id } },
				body: { dryRun: true }
			});
			if (!data) throw problemError(error, 'The preview failed.');
			return data;
		}
		if (selectedRootId === null) throw new Error('Choose a root folder.');
		if (kind === 'movie') {
			const { data, error } = await api.POST('/api/v1/movies/{id}/move', {
				params: { path: { id } },
				body: { rootFolderId: selectedRootId, dryRun: true }
			});
			if (!data) throw problemError(error, 'The preview failed.');
			return data;
		}
		const { data, error } = await api.POST('/api/v1/shows/{id}/move', {
			params: { path: { id } },
			body: { rootFolderId: selectedRootId, dryRun: true }
		});
		if (!data) throw problemError(error, 'The preview failed.');
		return data;
	}

	const preview = createQuery(() => ({
		queryKey: [
			'organize-preview',
			mode,
			kind,
			id,
			mode === 'move' ? selectedRootId : null
		],
		enabled: open && (mode === 'rename' || selectedRootId !== null),
		retry: false,
		queryFn: fetchPreview
	}));

	const previewChanges = $derived(preview.data?.changes ?? []);
	const canApply = $derived(
		preview.isSuccess && previewChanges.length > 0 && (mode === 'rename' || selectedRootId !== null)
	);
	const rootOptionsLabel = $derived(
		choices.find((folder) => folder.id === selectedRootId)?.path ?? 'Choose a root folder'
	);

	const apply = createMutation(() => ({
		mutationFn: async () => {
			if (mode === 'rename') {
				if (kind === 'movie') {
					const { data, error } = await api.POST('/api/v1/movies/{id}/rename', {
						params: { path: { id } },
						body: { dryRun: false }
					});
					if (!data) throw problemError(error, 'The files could not be renamed.');
					return data;
				}
				const { data, error } = await api.POST('/api/v1/shows/{id}/rename', {
					params: { path: { id } },
					body: { dryRun: false }
				});
				if (!data) throw problemError(error, 'The files could not be renamed.');
				return data;
			}
			if (selectedRootId === null) throw new Error('Choose a root folder.');
			if (kind === 'movie') {
				const { data, error } = await api.POST('/api/v1/movies/{id}/move', {
					params: { path: { id } },
					body: { rootFolderId: selectedRootId, dryRun: false }
				});
				if (!data) throw problemError(error, 'The title could not be moved.');
				return data;
			}
			const { data, error } = await api.POST('/api/v1/shows/{id}/move', {
				params: { path: { id } },
				body: { rootFolderId: selectedRootId, dryRun: false }
			});
			if (!data) throw problemError(error, 'The title could not be moved.');
			return data;
		},
		onSuccess: async () => {
			open = false;
			const invalidated = [
				queryClient.invalidateQueries({ queryKey: ['root-folders'] }),
				queryClient.invalidateQueries({ queryKey: ['organize-preview'] })
			];
			if (kind === 'movie') {
				invalidated.push(
					queryClient.invalidateQueries({ queryKey: ['movies'] }),
					queryClient.invalidateQueries({ queryKey: ['movie', id] }),
					queryClient.invalidateQueries({ queryKey: ['movie', id, 'files'] }),
					queryClient.invalidateQueries({ queryKey: ['movie', id, 'subtitles'] })
				);
			} else {
				invalidated.push(
					queryClient.invalidateQueries({ queryKey: ['shows'] }),
					queryClient.invalidateQueries({ queryKey: ['show', id] })
				);
			}
			await Promise.all(invalidated);
		},
		onError: (error) => (failure = error.message)
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content
		class="max-h-[90svh] overflow-y-auto sm:max-w-2xl"
		onEscapeKeydown={(event) => {
			if (apply.isPending) event.preventDefault();
		}}
		onInteractOutside={(event) => {
			if (apply.isPending) event.preventDefault();
		}}
	>
		<Dialog.Header>
			<Dialog.Title>
				{mode === 'rename' ? `Rename files of ${title}` : `Move ${title}`}
			</Dialog.Title>
			<Dialog.Description>
				{#if mode === 'rename'}
					Apply the saved naming templates to the folder and files of {title}. Subtitles and
					side files move with their video.
				{:else}
					Move the folder of {title} to another root folder of the same kind. Files and
					subtitles move with it.
				{/if}
			</Dialog.Description>
		</Dialog.Header>

		{#if mode === 'move'}
			{#if moveTargets.isPending}
				<p class="text-sm text-muted-foreground">Loading root folders…</p>
			{:else if moveTargets.isError}
				<p role="alert" class="text-sm text-destructive">{moveTargets.error.message}</p>
			{:else if choices.length === 0}
				<p class="text-sm text-muted-foreground">
					There is no other {kind === 'movie' ? 'movie' : 'show'} root folder this account can
					edit.
				</p>
			{:else}
				<Field.FieldGroup>
					<Field.Field>
						<Field.FieldLabel for="move-target-root">Target root folder</Field.FieldLabel>
						<Select.Root
							type="single"
							value={selectedRootId === null ? '' : String(selectedRootId)}
							onValueChange={(value) => {
								chosenRootId = Number(value);
								failure = '';
							}}
						>
							<Select.Trigger id="move-target-root" class="w-full">
								{rootOptionsLabel}
							</Select.Trigger>
							<Select.Content>
								{#each choices as folder (folder.id)}
									<Select.Item value={String(folder.id)} label={folder.path} />
								{/each}
							</Select.Content>
						</Select.Root>
					</Field.Field>
				</Field.FieldGroup>
			{/if}
		{/if}

		{#if preview.isPending}
			<p class="text-sm text-muted-foreground">Building the preview…</p>
		{:else if preview.isError}
			<p role="alert" class="text-sm text-destructive">{preview.error.message}</p>
		{:else if preview.data}
			{#if previewChanges.length === 0}
				<p class="text-sm text-muted-foreground">
					{mode === 'rename'
						? 'The folder and files already match the naming templates.'
						: 'The title is already in this root folder.'}
				</p>
			{:else}
				<div class="max-h-72 overflow-y-auto rounded-lg border">
					<Table.Root>
						<Table.Header>
							<Table.Row>
								<Table.Head>Change</Table.Head>
								<Table.Head>Current path</Table.Head>
								<Table.Head>New path</Table.Head>
							</Table.Row>
						</Table.Header>
						<Table.Body>
							{#each previewChanges as change (`${change.kind}:${change.oldPath}`)}
								<Table.Row>
									<Table.Cell class="whitespace-nowrap">
										{pathKindLabel(change.kind)}
									</Table.Cell>
									<Table.Cell>
										<code class="break-all text-xs">{change.oldPath}</code>
									</Table.Cell>
									<Table.Cell>
										<code class="break-all text-xs">{change.newPath}</code>
									</Table.Cell>
								</Table.Row>
							{/each}
						</Table.Body>
					</Table.Root>
				</div>
				<p class="text-xs text-muted-foreground">
					{changeCountLabel(previewChanges.length)} Nothing has been moved yet.
				</p>
			{/if}
		{/if}

		{#if failure}
			<p role="alert" class="text-sm text-destructive">{failure}</p>
		{/if}

		<Dialog.Footer>
			<Button
				type="button"
				variant="outline"
				disabled={apply.isPending}
				onclick={() => (open = false)}
			>
				Cancel
			</Button>
			<Button
				type="button"
				disabled={!canApply || apply.isPending}
				onclick={() => apply.mutate()}
			>
				{apply.isPending
					? mode === 'rename'
						? 'Renaming…'
						: 'Moving…'
					: mode === 'rename'
						? 'Rename'
						: 'Move'}
			</Button>
		</Dialog.Footer>
	</Dialog.Content>
</Dialog.Root>
