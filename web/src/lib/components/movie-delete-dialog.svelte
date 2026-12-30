<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import type { Movie } from '#lib/library.js';

	let { open = $bindable(false), movie }: { open: boolean; movie: Movie } = $props();

	let deleteFiles = $derived.by(() => {
		void open;
		void movie.id;
		return false;
	});
	let addImportExclusion = $derived.by(() => {
		void open;
		void movie.id;
		return false;
	});
	let failure = $derived.by(() => {
		void open;
		void movie.id;
		return '';
	});

	const queryClient = useQueryClient();
	const remove = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.DELETE('/api/v1/movies/{id}', {
				params: { path: { id: movie.id }, query: { deleteFiles, addImportExclusion } }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onSuccess: async () => {
			const excluded = addImportExclusion;
			open = false;
			queryClient.removeQueries({ queryKey: ['movie', movie.id] });
			await queryClient.invalidateQueries({ queryKey: ['movies'] });
			if (excluded) {
				await queryClient.invalidateQueries({ queryKey: ['import-exclusions'] });
			}
			await goto(resolve('library'));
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
			<AlertDialog.Title>Delete {movie.title}?</AlertDialog.Title>
			<AlertDialog.Description>
				Unseenarr forgets the movie. The folder <code class="break-all">{movie.folderName}</code> stays
				on disk unless you tick the delete box below. Removing the movie from Unseenarr cannot be
				undone.
			</AlertDialog.Description>
		</AlertDialog.Header>
		<div class="flex flex-col gap-3">
			<Label class="gap-2 font-normal">
				<Checkbox bind:checked={deleteFiles} disabled={remove.isPending} />
				Also delete the movie folder and its files from disk
			</Label>
			<div class="flex flex-col gap-1">
				<Label class="gap-2 font-normal">
					<Checkbox
						bind:checked={addImportExclusion}
						disabled={remove.isPending}
						aria-describedby="movie-import-exclusion-help"
					/>
					Exclude from imports
				</Label>
				<p id="movie-import-exclusion-help" class="ps-6 text-sm text-muted-foreground">
					The movie is not added again from any source, including manual adds and request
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
