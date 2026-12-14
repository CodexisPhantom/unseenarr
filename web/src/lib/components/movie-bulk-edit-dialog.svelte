<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import {
		movieBulkBody,
		movieEditHasChanges,
		type BulkMovieEdit
	} from '#lib/bulk-edit.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { availabilityNames } from '#lib/library.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	type Tag = { id: number; label: string };
	type Choice = { id: number; name: string };

	let {
		open = $bindable(false),
		ids,
		tags,
		profiles,
		onsaved
	}: {
		open: boolean;
		ids: readonly number[];
		tags: readonly Tag[];
		/** Movie quality profiles to offer as the new primary profile. */
		profiles: readonly Choice[];
		onsaved?: () => void;
	} = $props();

	let monitoredChoice = $state('');
	let availability = $state('');
	let profileId = $state('');
	let addTagIds = $state<number[]>([]);
	let removeTagIds = $state<number[]>([]);
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	// Start from no changes each time the dialog opens.
	$effect(() => {
		if (!open) return;
		monitoredChoice = '';
		availability = '';
		profileId = '';
		addTagIds = [];
		removeTagIds = [];
		failure = '';
		fieldErrors = {};
	});

	const edit = $derived<BulkMovieEdit>({
		...(monitoredChoice === '' ? {} : { monitored: monitoredChoice === 'true' }),
		...(availability === '' ? {} : { minimumAvailability: availability }),
		...(profileId === '' ? {} : { qualityProfileId: Number(profileId) }),
		addTags: addTagIds,
		removeTags: removeTagIds
	});
	const hasChanges = $derived(movieEditHasChanges(edit));

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.POST('/api/v1/movies/bulk-edit', {
				body: movieBulkBody(ids, edit)
			});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['movies'] });
			onsaved?.();
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['monitored', 'minimumAvailability', 'qualityProfileId', 'addTags', 'removeTags']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));

	function toggle(list: number[], id: number, on: boolean): number[] {
		return on ? [...list, id] : list.filter((tag) => tag !== id);
	}
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-md">
		<Dialog.Header>
			<Dialog.Title>Edit {ids.length} movies</Dialog.Title>
			<Dialog.Description>
				The same change applies to every selected movie, or to none of them. Folders
				and root folders do not change.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				save.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="bulk-movie-monitored">Monitored</Label>
				<Select.Root type="single" bind:value={monitoredChoice}>
					<Select.Trigger id="bulk-movie-monitored" class="w-full">
						{monitoredChoice === ''
							? 'Leave unchanged'
							: monitoredChoice === 'true'
								? 'Monitored'
								: 'Not monitored'}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="" label="Leave unchanged" />
						<Select.Item value="true" label="Monitored" />
						<Select.Item value="false" label="Not monitored" />
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.monitored} />
			</div>
			<div class="grid gap-2">
				<Label for="bulk-movie-availability">Minimum availability</Label>
				<Select.Root type="single" bind:value={availability}>
					<Select.Trigger id="bulk-movie-availability" class="w-full">
						{availability === ''
							? 'Leave unchanged'
							: (availabilityNames[availability] ?? availability)}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="" label="Leave unchanged" />
						{#each Object.entries(availabilityNames) as [value, label] (value)}
							<Select.Item {value} {label} />
						{/each}
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.minimumAvailability} />
			</div>
			{#if profiles.length > 0}
				<div class="grid gap-2">
					<Label for="bulk-movie-profile">Primary quality profile</Label>
					<Select.Root type="single" bind:value={profileId}>
						<Select.Trigger id="bulk-movie-profile" class="w-full">
							{profileId === ''
								? 'Leave unchanged'
								: (profiles.find((choice) => choice.id === Number(profileId))?.name ??
									'Leave unchanged')}
						</Select.Trigger>
						<Select.Content>
							<Select.Item value="" label="Leave unchanged" />
							{#each profiles as choice (choice.id)}
								<Select.Item value={String(choice.id)} label={choice.name} />
							{/each}
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.qualityProfileId} />
					<p class="text-xs text-muted-foreground">
						A profile a movie does not have yet is attached and made primary.
					</p>
				</div>
			{/if}
			{#if tags.length > 0}
				<fieldset class="grid gap-2">
					<legend class="mb-1 text-sm font-medium">Add tags</legend>
					{#each tags as tag (tag.id)}
						<Label class="gap-2 font-normal">
							<Checkbox
								checked={addTagIds.includes(tag.id)}
								onCheckedChange={(on) => (addTagIds = toggle(addTagIds, tag.id, on === true))}
							/>
							{tag.label}
						</Label>
					{/each}
					<FieldError message={fieldErrors.addTags} />
				</fieldset>
				<fieldset class="grid gap-2">
					<legend class="mb-1 text-sm font-medium">Remove tags</legend>
					{#each tags as tag (tag.id)}
						<Label class="gap-2 font-normal">
							<Checkbox
								checked={removeTagIds.includes(tag.id)}
								onCheckedChange={(on) =>
									(removeTagIds = toggle(removeTagIds, tag.id, on === true))}
							/>
							{tag.label}
						</Label>
					{/each}
					<FieldError message={fieldErrors.removeTags} />
				</fieldset>
			{/if}
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending || !hasChanges}>
					Apply to {ids.length} {ids.length === 1 ? 'movie' : 'movies'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
