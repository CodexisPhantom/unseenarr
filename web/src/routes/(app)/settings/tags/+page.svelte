<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import TagFormDialog from '#lib/components/tag-form-dialog.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { session } from '#lib/session.svelte.js';
	import { problemMessage } from '#lib/subtitles.js';
	import type { Tag } from '#lib/tags.js';

	const read = $derived(session.can('library:read'));
	const manage = $derived(session.can('library:edit'));

	const tags = createQuery(() => ({
		queryKey: ['tags'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/tags');
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		}
	}));

	let formOpen = $state(false);
	let editing = $state<Tag | null>(null);
	let deleting = $state<Tag | null>(null);
	let failure = $state('');

	const queryClient = useQueryClient();
	const remove = createMutation(() => ({
		mutationFn: async (tag: Tag) => {
			const { error } = await api.DELETE('/api/v1/tags/{id}', {
				params: { path: { id: tag.id } }
			});
			if (error) throw new Error(problemMessage(error));
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['tags'] })
	}));
</script>

<svelte:head>
	<title>Tags · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<div class="flex items-center justify-between">
		<h1 class="text-2xl font-semibold">Tags</h1>
		{#if manage}
			<Button
				onclick={() => {
					editing = null;
					formOpen = true;
				}}
			>
				New tag
			</Button>
		{/if}
	</div>
	<p class="mt-1 text-sm text-muted-foreground">
		Tags group movies and shows, and choose which indexers and download clients serve them.
	</p>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if tags.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if tags.isError}
		<p role="alert" class="mt-4 text-destructive">{tags.error.message}</p>
	{:else if tags.data.length === 0}
		<p class="mt-4 text-muted-foreground">There are no tags.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Label</Table.Head>
					{#if manage}<Table.Head class="text-end">Actions</Table.Head>{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each tags.data as tag (tag.id)}
					<Table.Row>
						<Table.Cell class="font-medium">{tag.label}</Table.Cell>
						{#if manage}
							<Table.Cell class="space-x-2 text-end">
								<Button
									variant="outline"
									size="sm"
									onclick={() => {
										editing = tag;
										formOpen = true;
									}}
								>
									Rename
								</Button>
								<Button variant="outline" size="sm" onclick={() => (deleting = tag)}>
									Delete
								</Button>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	{#if manage}
		<TagFormDialog bind:open={formOpen} tag={editing} />

		<AlertDialog.Root open={deleting !== null} onOpenChange={(open) => !open && (deleting = null)}>
			<AlertDialog.Content>
				<AlertDialog.Header>
					<AlertDialog.Title>Delete {deleting?.label}?</AlertDialog.Title>
					<AlertDialog.Description>
						A tag that a movie, show, indexer or download client carries cannot be deleted.
						This cannot be undone.
					</AlertDialog.Description>
				</AlertDialog.Header>
				<AlertDialog.Footer>
					<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
					<AlertDialog.Action
						onclick={() => {
							if (deleting) remove.mutate(deleting);
							deleting = null;
						}}
					>
						Delete
					</AlertDialog.Action>
				</AlertDialog.Footer>
			</AlertDialog.Content>
		</AlertDialog.Root>
	{/if}
{/if}
