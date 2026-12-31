<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { indexerBulkBody, indexerEditHasChanges, type IndexerBulkEdit } from '#lib/indexer-bulk.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import type { Proxy } from '#lib/proxy.js';
	import type { Tag } from '#lib/tags.js';

	let {
		open = $bindable(false),
		ids,
		tags = [],
		proxies = [],
		onsaved
	}: {
		open: boolean;
		ids: readonly number[];
		tags?: readonly Tag[];
		proxies?: readonly Proxy[];
		onsaved?: () => void;
	} = $props();

	let enabled = $state('');
	let priority = $state<number | null>(null);
	let proxy = $state('');
	let enableRss = $state('');
	let enableAutomaticSearch = $state('');
	let enableInteractiveSearch = $state('');
	let addTagIds = $state<number[]>([]);
	let removeTagIds = $state<number[]>([]);
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	// Start from no changes each time the dialog opens.
	$effect(() => {
		if (!open) return;
		enabled = '';
		priority = null;
		proxy = '';
		enableRss = '';
		enableAutomaticSearch = '';
		enableInteractiveSearch = '';
		addTagIds = [];
		removeTagIds = [];
		failure = '';
		fieldErrors = {};
	});

	const priorityProblem = $derived.by(() => {
		if (priority === null) return '';
		if (!Number.isInteger(priority) || priority < 1 || priority > 50) {
			return 'Priority is a whole number from 1 to 50.';
		}
		return '';
	});

	const parsedPriority = $derived(priority === null ? undefined : priority);
	const edit = $derived<IndexerBulkEdit>({
		...(enabled === '' ? {} : { enabled: enabled === 'true' }),
		...(parsedPriority === undefined ? {} : { priority: parsedPriority }),
		...(proxy === '' ? {} : { proxyId: proxy === 'none' ? null : Number(proxy) }),
		...(enableRss === '' ? {} : { enableRss: enableRss === 'true' }),
		...(enableAutomaticSearch === ''
			? {}
			: { enableAutomaticSearch: enableAutomaticSearch === 'true' }),
		...(enableInteractiveSearch === ''
			? {}
			: { enableInteractiveSearch: enableInteractiveSearch === 'true' }),
		addTags: addTagIds,
		removeTags: removeTagIds
	});
	const hasChanges = $derived(indexerEditHasChanges(edit) && priorityProblem === '');

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.POST('/api/v1/indexers/bulk-edit', {
				body: indexerBulkBody(ids, edit)
			});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['indexers'] });
			onsaved?.();
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: [
					'enabled',
					'priority',
					'proxyId',
					'enableRss',
					'enableAutomaticSearch',
					'enableInteractiveSearch',
					'addTags',
					'removeTags'
				]
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));

	function toggle(list: number[], id: number, on: boolean): number[] {
		return on ? [...list, id] : list.filter((tagId) => tagId !== id);
	}

	function triLabel(value: string, on: string, off: string): string {
		if (value === '') return 'Leave unchanged';
		return value === 'true' ? on : off;
	}

	function proxyLabel(value: string): string {
		if (value === '') return 'Leave unchanged';
		if (value === 'none') return 'No proxy';
		return proxies.find((candidate) => String(candidate.id) === value)?.name ?? `Proxy #${value}`;
	}
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-lg">
		<Dialog.Header>
			<Dialog.Title>Edit {ids.length} indexers</Dialog.Title>
			<Dialog.Description>
				Leave a field unchanged to keep its stored value on every selected indexer. The URL and
				API key do not change.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (hasChanges && !save.isPending) save.mutate();
			}}
		>
			<Field.FieldGroup class="gap-4">
				<Field.Field data-invalid={Boolean(fieldErrors.enabled)}>
					<Field.FieldLabel for="bulk-indexer-enabled">Enabled</Field.FieldLabel>
					<Select.Root type="single" bind:value={enabled}>
						<Select.Trigger id="bulk-indexer-enabled" class="w-full">
							{triLabel(enabled, 'Enabled', 'Disabled')}
						</Select.Trigger>
						<Select.Content>
							<Select.Group>
								<Select.Item value="" label="Leave unchanged" />
								<Select.Item value="true" label="Enabled" />
								<Select.Item value="false" label="Disabled" />
							</Select.Group>
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.enabled} />
				</Field.Field>

				<Field.Field
					data-invalid={Boolean(priorityProblem || fieldErrors.priority)}
				>
					<Field.FieldLabel for="bulk-indexer-priority">Priority</Field.FieldLabel>
					<Input
						id="bulk-indexer-priority"
						type="number"
						min={1}
						max={50}
						placeholder="Leave unchanged"
						aria-invalid={Boolean(priorityProblem || fieldErrors.priority)}
						bind:value={priority}
					/>
					<FieldError message={priorityProblem || fieldErrors.priority} />
					<Field.FieldDescription>1 to 50. The lower number wins a tie.</Field.FieldDescription>
				</Field.Field>

				<Field.Field data-invalid={Boolean(fieldErrors.proxyId)}>
					<Field.FieldLabel for="bulk-indexer-proxy">Proxy</Field.FieldLabel>
					<Select.Root type="single" bind:value={proxy}>
						<Select.Trigger id="bulk-indexer-proxy" class="w-full">
							{proxyLabel(proxy)}
						</Select.Trigger>
						<Select.Content>
							<Select.Group>
								<Select.Item value="" label="Leave unchanged" />
								<Select.Item value="none" label="No proxy" />
								{#each proxies as candidate (candidate.id)}
									<Select.Item value={String(candidate.id)} label={candidate.name} />
								{/each}
							</Select.Group>
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.proxyId} />
					<Field.FieldDescription>
						The proxy for this indexer's requests. No proxy connects directly.
					</Field.FieldDescription>
				</Field.Field>

				<Field.FieldSet>
					<Field.FieldLegend variant="label">Search</Field.FieldLegend>
					<Field.Field data-invalid={Boolean(fieldErrors.enableRss)}>
						<Field.FieldLabel for="bulk-indexer-rss">RSS sync</Field.FieldLabel>
						<Select.Root type="single" bind:value={enableRss}>
							<Select.Trigger id="bulk-indexer-rss" class="w-full">
								{triLabel(enableRss, 'On', 'Off')}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									<Select.Item value="" label="Leave unchanged" />
									<Select.Item value="true" label="On" />
									<Select.Item value="false" label="Off" />
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.enableRss} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.enableAutomaticSearch)}>
						<Field.FieldLabel for="bulk-indexer-automatic">Automatic search</Field.FieldLabel>
						<Select.Root type="single" bind:value={enableAutomaticSearch}>
							<Select.Trigger id="bulk-indexer-automatic" class="w-full">
								{triLabel(enableAutomaticSearch, 'On', 'Off')}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									<Select.Item value="" label="Leave unchanged" />
									<Select.Item value="true" label="On" />
									<Select.Item value="false" label="Off" />
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.enableAutomaticSearch} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.enableInteractiveSearch)}>
						<Field.FieldLabel for="bulk-indexer-interactive">Interactive search</Field.FieldLabel>
						<Select.Root type="single" bind:value={enableInteractiveSearch}>
							<Select.Trigger id="bulk-indexer-interactive" class="w-full">
								{triLabel(enableInteractiveSearch, 'On', 'Off')}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									<Select.Item value="" label="Leave unchanged" />
									<Select.Item value="true" label="On" />
									<Select.Item value="false" label="Off" />
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.enableInteractiveSearch} />
					</Field.Field>
				</Field.FieldSet>

				{#if tags.length > 0}
					<Field.FieldSet>
						<Field.FieldLegend variant="label">Add tags</Field.FieldLegend>
						<div class="flex flex-wrap gap-x-4 gap-y-2">
							{#each tags as tag (tag.id)}
								<Field.Field orientation="horizontal" class="w-auto">
									<Checkbox
										id="bulk-indexer-add-tag-{tag.id}"
										checked={addTagIds.includes(tag.id)}
										onCheckedChange={(on) =>
											(addTagIds = toggle(addTagIds, tag.id, on === true))}
									/>
									<Field.FieldLabel
										for="bulk-indexer-add-tag-{tag.id}"
										class="font-normal">{tag.label}</Field.FieldLabel
									>
								</Field.Field>
							{/each}
						</div>
						<FieldError message={fieldErrors.addTags} />
					</Field.FieldSet>
					<Field.FieldSet>
						<Field.FieldLegend variant="label">Remove tags</Field.FieldLegend>
						<div class="flex flex-wrap gap-x-4 gap-y-2">
							{#each tags as tag (tag.id)}
								<Field.Field orientation="horizontal" class="w-auto">
									<Checkbox
										id="bulk-indexer-remove-tag-{tag.id}"
										checked={removeTagIds.includes(tag.id)}
										onCheckedChange={(on) =>
											(removeTagIds = toggle(removeTagIds, tag.id, on === true))}
									/>
									<Field.FieldLabel
										for="bulk-indexer-remove-tag-{tag.id}"
										class="font-normal">{tag.label}</Field.FieldLabel
									>
								</Field.Field>
							{/each}
						</div>
						<FieldError message={fieldErrors.removeTags} />
					</Field.FieldSet>
				{/if}
			</Field.FieldGroup>

			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending || !hasChanges}>
					Apply to {ids.length} {ids.length === 1 ? 'indexer' : 'indexers'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
