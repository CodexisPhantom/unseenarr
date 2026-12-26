<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		changes,
		draftOf,
		problem as draftProblem,
		type Draft,
		type QualityDefinition
	} from '#lib/quality-definitions.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { syncDraft } from '#lib/settings-forms.js';

	let { definition, manage }: { definition: QualityDefinition; manage: boolean } = $props();

	let draft = $state<Draft>(untrack(() => draftOf(definition)));
	let loaded: QualityDefinition | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const next = definition;
		const reset = untrack(() => {
			const synced = syncDraft(draft, loaded, next, draftOf, changes);
			const changed = synced !== draft;
			draft = synced;
			return changed;
		});
		loaded = next;
		if (reset) {
			failure = '';
			fieldErrors = {};
		}
	});

	const body = $derived(changes(draft, definition));
	const dirty = $derived(Object.keys(body).length > 0);
	const problem = $derived(dirty ? draftProblem(draft) : '');

	function mergeSaved(current: Draft, submitted: Draft, saved: QualityDefinition): Draft {
		const next = draftOf(saved);
		return {
			title: current.title === submitted.title ? next.title : current.title,
			minSize: current.minSize === submitted.minSize ? next.minSize : current.minSize,
			preferredSize:
				current.preferredSize === submitted.preferredSize
					? next.preferredSize
					: current.preferredSize,
			maxSize: current.maxSize === submitted.maxSize ? next.maxSize : current.maxSize
		};
	}

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async () => {
			const submitted = { ...draft };
			const patch = changes(submitted, definition);
			const { data, error } =
				definition.mediaKind === 'show'
					? await api.PATCH('/api/v1/quality-definitions/{mediaKind}/{qualityId}', {
							params: {
								path: { mediaKind: definition.mediaKind, qualityId: definition.qualityId }
							},
							body: patch
						})
					: await api.PATCH('/api/v1/quality-definitions/{qualityId}', {
							params: { path: { qualityId: definition.qualityId } },
							body: patch
						});
			if (error) throw problemError(error);
			return { saved: data, submitted };
		},
		onSuccess: ({ saved, submitted }) => {
			if (saved) {
				draft = mergeSaved(draft, submitted, saved);
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['minSize', 'preferredSize', 'maxSize']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () =>
			Promise.all([
				queryClient.invalidateQueries({ queryKey: ['quality-definitions'] }),
				queryClient.invalidateQueries({ queryKey: ['quality-definitions-show'] })
			])
	}));

	const label = (what: string) => `${what} of ${definition.name}`;
</script>

<Table.Row>
	<Table.Cell class="font-medium">
		{definition.name}
		{#if failure || problem}
			<p role="alert" class="text-xs font-normal text-destructive">{failure || problem}</p>
		{/if}
	</Table.Cell>
	<Table.Cell>
		<Input
			type="number"
			min="0"
			step="any"
			class="w-24"
			aria-label={label('Minimum')}
			disabled={!manage}
			bind:value={draft.minSize}
		/>
		<FieldError class="text-xs text-destructive" message={fieldErrors.minSize} />
	</Table.Cell>
	<Table.Cell>
		<Input
			type="number"
			min="0"
			step="any"
			class="w-24"
			aria-label={label('Preferred size')}
			placeholder="None"
			disabled={!manage}
			bind:value={draft.preferredSize}
		/>
		<FieldError class="text-xs text-destructive" message={fieldErrors.preferredSize} />
	</Table.Cell>
	<Table.Cell>
		<Input
			type="number"
			min="0"
			step="any"
			class="w-24"
			aria-label={label('Maximum')}
			placeholder="No limit"
			disabled={!manage}
			bind:value={draft.maxSize}
		/>
		<FieldError class="text-xs text-destructive" message={fieldErrors.maxSize} />
	</Table.Cell>
	{#if manage}
		<Table.Cell class="text-end">
			<Button
				size="sm"
				disabled={!dirty || problem !== '' || save.isPending}
				onclick={() => save.mutate()}
			>
				Save
			</Button>
		</Table.Cell>
	{/if}
</Table.Row>
