<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { kindLabel, providerIds, type ImportExclusion } from '#lib/import-exclusions.js';
	import { formatDate } from '#lib/library.js';
	import { session } from '#lib/session.svelte.js';

	const read = $derived(session.can('library:read'));
	const canRemove = $derived(session.can('library:delete'));

	const exclusions = createQuery(() => ({
		queryKey: ['import-exclusions'],
		enabled: read,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/import-exclusions');
			if (!data) {
				throw new Error(error?.detail ?? error?.title ?? 'The import exclusions could not be loaded.');
			}
			return data;
		}
	}));

	let removing = $state<ImportExclusion | null>(null);
	let confirmOpen = $state(false);
	let failure = $state('');

	const queryClient = useQueryClient();
	const removeExclusion = createMutation(() => ({
		mutationFn: async (item: ImportExclusion) => {
			const { error } = await api.DELETE('/api/v1/import-exclusions/{id}', {
				params: { path: { id: item.id } }
			});
			if (error) {
				throw new Error(error.detail ?? error.title ?? 'The exclusion could not be removed.');
			}
		},
		onMutate: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['import-exclusions'] })
	}));
</script>

<svelte:head>
	<title>Import exclusions · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<h1 class="text-2xl font-semibold">Import exclusions</h1>
	<p class="mt-1 max-w-3xl text-sm text-muted-foreground">
		Titles on this list are not added again from any source. Choose "Exclude from imports" when you
		delete a movie or show, and remove the exclusion here to let it be added again.
	</p>
	{#if !canRemove}
		<p class="mt-2 text-sm text-muted-foreground">
			Removing an exclusion needs <code>library:delete</code>.
		</p>
	{/if}

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if exclusions.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if exclusions.isError}
		<p role="alert" class="mt-4 text-destructive">{exclusions.error.message}</p>
	{:else if exclusions.data.length === 0}
		<p class="mt-4 text-muted-foreground">No titles are excluded from imports.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Title</Table.Head>
					<Table.Head>Kind</Table.Head>
					<Table.Head>Provider IDs</Table.Head>
					<Table.Head class="w-28">Excluded on</Table.Head>
					{#if canRemove}<Table.Head class="text-end">Actions</Table.Head>{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each exclusions.data as item (item.id)}
					<Table.Row>
						<Table.Cell class="font-medium">{item.title}</Table.Cell>
						<Table.Cell>
							<Badge variant="secondary">{kindLabel(item.kind)}</Badge>
						</Table.Cell>
						<Table.Cell class="font-mono text-xs">{providerIds(item)}</Table.Cell>
						<Table.Cell class="whitespace-nowrap tabular-nums">
							{formatDate(item.createdAt)}
						</Table.Cell>
						{#if canRemove}
							<Table.Cell class="text-end">
								<Button
									variant="outline"
									size="sm"
									disabled={removeExclusion.isPending}
									onclick={() => {
										removing = item;
										confirmOpen = true;
									}}
								>
									Remove
								</Button>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	{#if canRemove}
		<AlertDialog.Root bind:open={confirmOpen}>
			<AlertDialog.Content>
				<AlertDialog.Header>
					<AlertDialog.Title>Remove this exclusion?</AlertDialog.Title>
					<AlertDialog.Description>
						{#if removing}Unseenarr can add {removing.title} again.{/if}
					</AlertDialog.Description>
				</AlertDialog.Header>
				<AlertDialog.Footer>
					<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
					<AlertDialog.Action
						onclick={() => {
							if (removing) removeExclusion.mutate(removing);
							confirmOpen = false;
						}}
					>
						Remove
					</AlertDialog.Action>
				</AlertDialog.Footer>
			</AlertDialog.Content>
		</AlertDialog.Root>
	{/if}
{/if}
