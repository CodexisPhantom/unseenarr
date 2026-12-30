<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import {
		bulkDeleteBody,
		bulkDeleteCheckboxLabel,
		bulkDeleteDescription,
		bulkDeleteHeading,
		type BulkDeleteKind,
		type BulkDeleteResult
	} from '#lib/bulk-delete.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		kind,
		ids,
		ondeleted
	}: {
		open: boolean;
		kind: BulkDeleteKind;
		ids: readonly number[];
		ondeleted?: (result: BulkDeleteResult) => void;
	} = $props();

	let deleteFiles = $state(false);
	let addImportExclusion = $state(false);
	let failure = $state('');

	// Start from the same choices as the single delete each time the dialog opens.
	$effect(() => {
		if (!open) return;
		deleteFiles = false;
		addImportExclusion = false;
		failure = '';
	});

	const queryClient = useQueryClient();
	const remove = createMutation(() => ({
		mutationFn: async (): Promise<BulkDeleteResult> => {
			const body = bulkDeleteBody(ids, deleteFiles, addImportExclusion);
			if (kind === 'movie') {
				const { data, error } = await api.POST('/api/v1/movies/bulk-delete', { body });
				if (error || !data) throw problemError(error, 'The movies could not be deleted.');
				return data;
			}
			const { data, error } = await api.POST('/api/v1/shows/bulk-delete', { body });
			if (error || !data) throw problemError(error, 'The shows could not be deleted.');
			return data;
		},
		onSuccess: async (data) => {
			const excluded = addImportExclusion;
			for (const item of data.deleted) {
				queryClient.removeQueries({ queryKey: [kind, item.id] });
			}
			await queryClient.invalidateQueries({
				queryKey: [kind === 'movie' ? 'movies' : 'shows']
			});
			if (excluded) {
				await queryClient.invalidateQueries({ queryKey: ['import-exclusions'] });
			}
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
			<AlertDialog.Title>{bulkDeleteHeading(kind, ids.length)}</AlertDialog.Title>
			<AlertDialog.Description>
				{bulkDeleteDescription(kind, ids.length, deleteFiles)}
			</AlertDialog.Description>
		</AlertDialog.Header>
		<Label class="gap-2 font-normal">
			<Checkbox bind:checked={deleteFiles} disabled={remove.isPending} />
			{bulkDeleteCheckboxLabel(kind, ids.length)}
		</Label>
		<div class="flex flex-col gap-1">
			<Label class="gap-2 font-normal">
				<Checkbox
					bind:checked={addImportExclusion}
					disabled={remove.isPending}
					aria-describedby="bulk-import-exclusion-help"
				/>
				Exclude from imports
			</Label>
			<p id="bulk-import-exclusion-help" class="ps-6 text-sm text-muted-foreground">
				The selected titles are not added again from any source, including manual adds and request
				fulfilment, until you remove them on the Import exclusions page.
			</p>
		</div>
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
