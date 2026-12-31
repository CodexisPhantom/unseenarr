<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { indexerBulkDeleteBody, type IndexerDeleted } from '#lib/indexer-bulk.js';
	import { problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		indexers,
		ondeleted
	}: {
		open: boolean;
		indexers: readonly { id: number; name: string }[];
		ondeleted?: (deleted: IndexerDeleted[]) => void;
	} = $props();

	let failure = $state('');

	$effect(() => {
		if (!open) return;
		failure = '';
	});

	const queryClient = useQueryClient();
	const remove = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/indexers/bulk-delete', {
				body: indexerBulkDeleteBody(indexers.map((indexer) => indexer.id))
			});
			if (error || !data) throw problemError(error, 'The indexers could not be deleted.');
			return data;
		},
		onSuccess: (data) => {
			void queryClient.invalidateQueries({ queryKey: ['indexers'] });
			void queryClient.invalidateQueries({ queryKey: ['indexer-statistics'] });
			ondeleted?.(data);
			open = false;
		},
		onError: (error) => (failure = error.message)
	}));
</script>

<AlertDialog.Root bind:open>
	<AlertDialog.Content
		onEscapeKeydown={(event) => {
			if (remove.isPending) event.preventDefault();
		}}
	>
		<AlertDialog.Header>
			<AlertDialog.Title>
				Delete {indexers.length} {indexers.length === 1 ? 'indexer' : 'indexers'}?
			</AlertDialog.Title>
			<AlertDialog.Description>
				{indexers.map((indexer) => indexer.name).join(', ')}. Unseenarr stops searching
				{indexers.length === 1 ? 'it' : 'them'}. This cannot be undone.
			</AlertDialog.Description>
		</AlertDialog.Header>
		{#if failure}
			<p role="alert" class="text-sm text-destructive">{failure}</p>
		{/if}
		<AlertDialog.Footer>
			<AlertDialog.Cancel disabled={remove.isPending}>Cancel</AlertDialog.Cancel>
			<AlertDialog.Action
				disabled={remove.isPending}
				onclick={(event) => {
					// Stay open until the request answers, so a failure is visible.
					event.preventDefault();
					if (!remove.isPending) remove.mutate();
				}}
			>
				Delete
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
