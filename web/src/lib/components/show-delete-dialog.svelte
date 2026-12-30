<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import type { Show } from '#lib/shows.js';

	let { open = $bindable(false), show }: { open: boolean; show: Show } = $props();

	let deleteFiles = $derived.by(() => {
		void open;
		void show.id;
		return false;
	});
	let addImportExclusion = $derived.by(() => {
		void open;
		void show.id;
		return false;
	});
	let failure = $derived.by(() => {
		void open;
		void show.id;
		return '';
	});

	const queryClient = useQueryClient();
	const remove = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.DELETE('/api/v1/shows/{id}', {
				params: { path: { id: show.id }, query: { deleteFiles, addImportExclusion } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: async () => {
			const excluded = addImportExclusion;
			open = false;
			queryClient.removeQueries({ queryKey: ['show', show.id] });
			await queryClient.invalidateQueries({ queryKey: ['shows'] });
			if (excluded) {
				await queryClient.invalidateQueries({ queryKey: ['import-exclusions'] });
			}
			await goto(resolve('shows'));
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
			<AlertDialog.Title>Delete {show.title}?</AlertDialog.Title>
			<AlertDialog.Description>
				Unseenarr forgets the show. The folder <code class="break-all">{show.folderName}</code> stays
				on disk unless you tick the delete box below. Removing the show from Unseenarr cannot be
				undone.
			</AlertDialog.Description>
		</AlertDialog.Header>
		<div class="flex flex-col gap-3">
			<Label class="gap-2 font-normal">
				<Checkbox bind:checked={deleteFiles} disabled={remove.isPending} />
				Also delete the show folder and its files from disk
			</Label>
			<div class="flex flex-col gap-1">
				<Label class="gap-2 font-normal">
					<Checkbox
						bind:checked={addImportExclusion}
						disabled={remove.isPending}
						aria-describedby="show-import-exclusion-help"
					/>
					Exclude from imports
				</Label>
				<p id="show-import-exclusion-help" class="ps-6 text-sm text-muted-foreground">
					The show is not added again from any source, including manual adds and request
					fulfilment, until you remove the exclusion on the Import exclusions page.
				</p>
			</div>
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
