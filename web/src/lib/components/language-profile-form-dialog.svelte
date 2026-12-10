<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import {
		draftOf,
		draftProblem,
		itemLabel,
		moveDraftItem,
		problemMessage,
		removeDraftItem,
		subtitleKinds,
		type Draft,
		type LanguageProfile,
		type SubtitleKind
	} from '#lib/subtitles.js';

	let {
		open = $bindable(false),
		profile
	}: {
		open: boolean;
		profile: LanguageProfile | null;
	} = $props();

	let draft = $state<Draft>(draftOf(null));
	let failure = $state('');

	const queryClient = useQueryClient();

	// Start from the profile being edited, or from a new one.
	$effect(() => {
		if (!open) return;
		draft = draftOf(profile);
		failure = '';
	});

	const problem = $derived(draftProblem(draft));
	const cutoffLabel = $derived(
		draft.cutoff === null
			? 'Look for every item'
			: `Stop after ${itemLabel(draft.items[draft.cutoff])}`
	);

	const save = createMutation(() => ({
		mutationFn: async () => {
			const body = {
				name: draft.name.trim(),
				items: draft.items.map((item) => ({ ...item, language: item.language.trim() })),
				cutoff: draft.cutoff
			};
			const { error } = profile
				? await api.PUT('/api/v1/language-profiles/{id}', {
						params: { path: { id: profile.id } },
						body
					})
				: await api.POST('/api/v1/language-profiles', { body });
			if (error) throw new Error(problemMessage(error));
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['language-profiles'] });
			open = false;
		},
		onError: (error) => (failure = error.message)
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>{profile ? `Edit ${profile.name}` : 'New language profile'}</Dialog.Title>
			<Dialog.Description>
				Order the wanted subtitles by preference. The cutoff stops the search once that subtitle
				and every one before it exist.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem) save.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="language-profile-name">Name</Label>
				<Input id="language-profile-name" required maxlength={64} bind:value={draft.name} />
			</div>
			<fieldset class="grid gap-2">
				<legend class="mb-1 text-sm font-medium">Wanted subtitles, most preferred first</legend>
				<div class="grid gap-2">
					{#each draft.items as item, index (index)}
						<div class="flex flex-wrap items-center gap-2">
							<Input
								aria-label={`Language of item ${index + 1}`}
								class="w-24 font-mono"
								maxlength={5}
								placeholder="en"
								required
								bind:value={draft.items[index].language}
							/>
							<Select.Root
								type="single"
								value={item.kind}
								onValueChange={(value) => (draft.items[index].kind = value as SubtitleKind)}
							>
								<Select.Trigger
									aria-label={`Kind of item ${index + 1}`}
									class="w-44"
								>
									{itemLabel(item)}
								</Select.Trigger>
								<Select.Content>
									{#each subtitleKinds as kind (kind.value)}
										<Select.Item value={kind.value} label={kind.label} />
									{/each}
								</Select.Content>
							</Select.Root>
							<Button
								type="button"
								variant="outline"
								size="sm"
								disabled={index === 0}
								aria-label={`Move ${itemLabel(item)} up`}
								onclick={() => (draft = moveDraftItem(draft, index, index - 1))}
							>
								Up
							</Button>
							<Button
								type="button"
								variant="outline"
								size="sm"
								disabled={index === draft.items.length - 1}
								aria-label={`Move ${itemLabel(item)} down`}
								onclick={() => (draft = moveDraftItem(draft, index, index + 1))}
							>
								Down
							</Button>
							<Button
								type="button"
								variant="outline"
								size="sm"
								aria-label={`Remove ${itemLabel(item)}`}
								onclick={() => (draft = removeDraftItem(draft, index))}
							>
								Remove
							</Button>
						</div>
					{/each}
				</div>
				<div>
					<Button
						type="button"
						variant="outline"
						size="sm"
						onclick={() =>
							(draft.items = [...draft.items, { language: 'en', kind: 'normal' }])}
					>
						Add a subtitle
					</Button>
				</div>
			</fieldset>
			<div class="grid gap-2">
				<Label for="language-profile-cutoff">Cutoff</Label>
				<Select.Root
					type="single"
					value={draft.cutoff === null ? 'none' : String(draft.cutoff)}
					onValueChange={(value) => (draft.cutoff = value === 'none' ? null : Number(value))}
					disabled={draft.items.length === 0}
				>
					<Select.Trigger id="language-profile-cutoff" class="w-full">
						{cutoffLabel}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="none" label="Look for every item" />
						{#each draft.items as item, index (index)}
							<Select.Item
								value={String(index)}
								label={`Stop after ${itemLabel(item)}`}
							/>
						{/each}
					</Select.Content>
				</Select.Root>
			</div>
			{#if failure || problem}
				<p role="alert" class="text-sm text-destructive">{failure || problem}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending || problem !== ''}>
					{save.isPending ? 'Saving…' : 'Save'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
