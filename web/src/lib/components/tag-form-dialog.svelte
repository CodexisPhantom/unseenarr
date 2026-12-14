<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { problemMessage } from '#lib/subtitles.js';
	import { normalizeTagLabel, tagProblem, type Tag } from '#lib/tags.js';

	let {
		open = $bindable(false),
		tag
	}: {
		open: boolean;
		tag: Tag | null;
	} = $props();

	let label = $state('');
	let failure = $state('');

	$effect(() => {
		if (!open) return;
		label = tag?.label ?? '';
		failure = '';
	});

	const problem = $derived(tagProblem(label));
	const unchanged = $derived(tag !== null && normalizeTagLabel(label) === tag.label);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async () => {
			const body = { label: normalizeTagLabel(label) };
			const { error } = tag
				? await api.PATCH('/api/v1/tags/{id}', { params: { path: { id: tag.id } }, body })
				: await api.POST('/api/v1/tags', { body });
			if (error) throw new Error(problemMessage(error));
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['tags'] });
			open = false;
		},
		onError: (error) => (failure = error.message)
	}));

	const canSave = $derived(problem === '' && !unchanged && !save.isPending);
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>{tag ? `Rename ${tag.label}` : 'New tag'}</Dialog.Title>
			<Dialog.Description>
				Tags group movies and shows, and choose which indexers and download clients serve them.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (canSave) save.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="tag-label">Label</Label>
				<Input
					id="tag-label"
					placeholder="4k-hdr"
					aria-describedby="tag-label-guidance"
					bind:value={label}
				/>
				<p id="tag-label-guidance" class="text-xs text-muted-foreground">
					Lower case letters, digits and `-`, up to 64 characters. Upper case is lowered.
				</p>
			</div>
			{#if failure || problem}
				<p role="alert" class="text-sm text-destructive">{failure || problem}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={!canSave}>
					{save.isPending ? 'Saving…' : tag ? 'Rename' : 'Create tag'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
