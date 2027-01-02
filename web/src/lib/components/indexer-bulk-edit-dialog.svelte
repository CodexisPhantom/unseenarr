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
	let enableCrossSeed = $state('');
	let queryLimit = $state<number | null>(null);
	let queryLimitPeriod = $state('');
	let grabLimit = $state<number | null>(null);
	let grabLimitPeriod = $state('');
	let requestTimeoutSeconds = $state<number | null>(null);
	let minimumSeeders = $state<number | null>(null);
	let clearMinimumSeeders = $state(false);
	let seedRatio = $state<number | null>(null);
	let clearSeedRatio = $state(false);
	let seedTimeMinutes = $state<number | null>(null);
	let clearSeedTimeMinutes = $state(false);
	let seasonPackSeedTimeMinutes = $state<number | null>(null);
	let clearSeasonPackSeedTimeMinutes = $state(false);
	let preferMagnet = $state('');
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
		enableCrossSeed = '';
		queryLimit = null;
		queryLimitPeriod = '';
		grabLimit = null;
		grabLimitPeriod = '';
		requestTimeoutSeconds = null;
		minimumSeeders = null;
		clearMinimumSeeders = false;
		seedRatio = null;
		clearSeedRatio = false;
		seedTimeMinutes = null;
		clearSeedTimeMinutes = false;
		seasonPackSeedTimeMinutes = null;
		clearSeasonPackSeedTimeMinutes = false;
		preferMagnet = '';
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

	const limitsProblem = $derived.by(() => {
		if (queryLimit !== null && (!Number.isInteger(queryLimit) || queryLimit < 0 || queryLimit > 1_000_000)) {
			return 'Query limit is a whole number from 0 to 1000000.';
		}
		if (grabLimit !== null && (!Number.isInteger(grabLimit) || grabLimit < 0 || grabLimit > 1_000_000)) {
			return 'Grab limit is a whole number from 0 to 1000000.';
		}
		if (
			requestTimeoutSeconds !== null &&
			(!Number.isInteger(requestTimeoutSeconds) ||
				requestTimeoutSeconds < 1 ||
				requestTimeoutSeconds > 300)
		) {
			return 'Request timeout is a whole number of seconds from 1 to 300.';
		}
		if (
			!clearMinimumSeeders &&
			minimumSeeders !== null &&
			(!Number.isInteger(minimumSeeders) ||
				minimumSeeders < 0 ||
				minimumSeeders > 2_147_483_647)
		) {
			return 'Minimum seeders is a whole number from 0 to 2147483647, or empty.';
		}
		if (!clearSeedRatio && seedRatio !== null && (!Number.isFinite(seedRatio) || seedRatio < 0)) {
			return 'Seed ratio is a number of 0 or more, or empty.';
		}
		if (
			!clearSeedTimeMinutes &&
			seedTimeMinutes !== null &&
			(!Number.isInteger(seedTimeMinutes) ||
				seedTimeMinutes < 0 ||
				seedTimeMinutes > 2_147_483_647)
		) {
			return 'Seed time is a whole number of minutes from 0 to 2147483647, or empty.';
		}
		if (
			!clearSeasonPackSeedTimeMinutes &&
			seasonPackSeedTimeMinutes !== null &&
			(!Number.isInteger(seasonPackSeedTimeMinutes) ||
				seasonPackSeedTimeMinutes < 0 ||
				seasonPackSeedTimeMinutes > 2_147_483_647)
		) {
			return 'Season pack seed time is a whole number of minutes from 0 to 2147483647, or empty.';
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
		...(enableCrossSeed === '' ? {} : { enableCrossSeed: enableCrossSeed === 'true' }),
		...(queryLimit === null ? {} : { queryLimit }),
		...(queryLimitPeriod === ''
			? {}
			: { queryLimitPeriod: queryLimitPeriod as 'hour' | 'day' }),
		...(grabLimit === null ? {} : { grabLimit }),
		...(grabLimitPeriod === ''
			? {}
			: { grabLimitPeriod: grabLimitPeriod as 'hour' | 'day' }),
		...(requestTimeoutSeconds === null ? {} : { requestTimeoutSeconds }),
		...(clearMinimumSeeders
			? { minimumSeeders: null }
			: minimumSeeders === null
				? {}
				: { minimumSeeders }),
		...(clearSeedRatio ? { seedRatio: null } : seedRatio === null ? {} : { seedRatio }),
		...(clearSeedTimeMinutes
			? { seedTimeMinutes: null }
			: seedTimeMinutes === null
				? {}
				: { seedTimeMinutes }),
		...(clearSeasonPackSeedTimeMinutes
			? { seasonPackSeedTimeMinutes: null }
			: seasonPackSeedTimeMinutes === null
				? {}
				: { seasonPackSeedTimeMinutes }),
		...(preferMagnet === '' ? {} : { preferMagnet: preferMagnet === 'true' }),
		addTags: addTagIds,
		removeTags: removeTagIds
	});
	const hasChanges = $derived(
		indexerEditHasChanges(edit) && priorityProblem === '' && limitsProblem === ''
	);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = await api.POST('/api/v1/indexers/bulk-edit', {
				body: indexerBulkBody(ids, edit)
			});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			void queryClient.invalidateQueries({ queryKey: ['indexer-statistics'] });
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
					'enableCrossSeed',
					'queryLimit',
					'queryLimitPeriod',
					'grabLimit',
					'grabLimitPeriod',
					'requestTimeoutSeconds',
					'minimumSeeders',
					'seedRatio',
					'seedTimeMinutes',
					'seasonPackSeedTimeMinutes',
					'preferMagnet',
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
			<Dialog.Title>
				Edit {ids.length} {ids.length === 1 ? 'indexer' : 'indexers'}
			</Dialog.Title>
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
						<Select.Trigger
							id="bulk-indexer-enabled"
							class="w-full"
							aria-invalid={Boolean(fieldErrors.enabled)}
						>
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
						<Select.Trigger
							id="bulk-indexer-proxy"
							class="w-full"
							aria-invalid={Boolean(fieldErrors.proxyId)}
						>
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
							<Select.Trigger
								id="bulk-indexer-rss"
								class="w-full"
								aria-invalid={Boolean(fieldErrors.enableRss)}
							>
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
							<Select.Trigger
								id="bulk-indexer-automatic"
								class="w-full"
								aria-invalid={Boolean(fieldErrors.enableAutomaticSearch)}
							>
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
							<Select.Trigger
								id="bulk-indexer-interactive"
								class="w-full"
								aria-invalid={Boolean(fieldErrors.enableInteractiveSearch)}
							>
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
					<Field.Field data-invalid={Boolean(fieldErrors.enableCrossSeed)}>
						<Field.FieldLabel for="bulk-indexer-cross-seed">Cross-seed</Field.FieldLabel>
						<Select.Root type="single" bind:value={enableCrossSeed}>
							<Select.Trigger
								id="bulk-indexer-cross-seed"
								class="w-full"
								aria-invalid={Boolean(fieldErrors.enableCrossSeed)}
							>
								{triLabel(enableCrossSeed, 'On', 'Off')}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									<Select.Item value="" label="Leave unchanged" />
									<Select.Item value="true" label="On" />
									<Select.Item value="false" label="Off" />
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.enableCrossSeed} />
					</Field.Field>
				</Field.FieldSet>

				<Field.FieldSet>
					<Field.FieldLegend variant="label">Limits and timeout</Field.FieldLegend>
					<Field.FieldDescription>
						Limits count Unseenarr operations, not each tracker request.
					</Field.FieldDescription>
					<Field.Field data-invalid={Boolean(fieldErrors.queryLimit)}>
						<Field.FieldLabel for="bulk-indexer-query-limit">Query limit</Field.FieldLabel>
						<Input
							id="bulk-indexer-query-limit"
							type="number"
							min={0}
							max={1000000}
							placeholder="Leave unchanged"
							aria-invalid={Boolean(fieldErrors.queryLimit)}
							bind:value={queryLimit}
						/>
						<FieldError message={fieldErrors.queryLimit} />
						<Field.FieldDescription>Maximum queries per period. 0 means no limit.</Field.FieldDescription>
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.queryLimitPeriod)}>
						<Field.FieldLabel for="bulk-indexer-query-limit-period">Query limit period</Field.FieldLabel>
						<Select.Root type="single" bind:value={queryLimitPeriod}>
							<Select.Trigger
								id="bulk-indexer-query-limit-period"
								class="w-full"
								aria-invalid={Boolean(fieldErrors.queryLimitPeriod)}
							>
								{queryLimitPeriod === '' ? 'Leave unchanged' : queryLimitPeriod === 'hour' ? 'Per hour' : 'Per day'}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									<Select.Item value="" label="Leave unchanged" />
									<Select.Item value="hour" label="Per hour" />
									<Select.Item value="day" label="Per day" />
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.queryLimitPeriod} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.grabLimit)}>
						<Field.FieldLabel for="bulk-indexer-grab-limit">Grab limit</Field.FieldLabel>
						<Input
							id="bulk-indexer-grab-limit"
							type="number"
							min={0}
							max={1000000}
							placeholder="Leave unchanged"
							aria-invalid={Boolean(fieldErrors.grabLimit)}
							bind:value={grabLimit}
						/>
						<FieldError message={fieldErrors.grabLimit} />
						<Field.FieldDescription>Maximum grabs per period. 0 means no limit.</Field.FieldDescription>
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.grabLimitPeriod)}>
						<Field.FieldLabel for="bulk-indexer-grab-limit-period">Grab limit period</Field.FieldLabel>
						<Select.Root type="single" bind:value={grabLimitPeriod}>
							<Select.Trigger
								id="bulk-indexer-grab-limit-period"
								class="w-full"
								aria-invalid={Boolean(fieldErrors.grabLimitPeriod)}
							>
								{grabLimitPeriod === '' ? 'Leave unchanged' : grabLimitPeriod === 'hour' ? 'Per hour' : 'Per day'}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									<Select.Item value="" label="Leave unchanged" />
									<Select.Item value="hour" label="Per hour" />
									<Select.Item value="day" label="Per day" />
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.grabLimitPeriod} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.requestTimeoutSeconds)}>
						<Field.FieldLabel for="bulk-indexer-request-timeout">Request timeout (seconds)</Field.FieldLabel>
						<Input
							id="bulk-indexer-request-timeout"
							type="number"
							min={1}
							max={300}
							placeholder="Leave unchanged"
							aria-invalid={Boolean(fieldErrors.requestTimeoutSeconds)}
							bind:value={requestTimeoutSeconds}
						/>
						<FieldError message={fieldErrors.requestTimeoutSeconds} />
						<Field.FieldDescription>1 to 300 seconds.</Field.FieldDescription>
					</Field.Field>
				</Field.FieldSet>

				<Field.FieldSet>
					<Field.FieldLegend variant="label">Seed goals</Field.FieldLegend>
					<Field.Field data-invalid={Boolean(fieldErrors.minimumSeeders)}>
						<Field.FieldLabel for="bulk-indexer-minimum-seeders">Minimum seeders</Field.FieldLabel>
						<Input
							id="bulk-indexer-minimum-seeders"
							type="number"
							min={0}
							placeholder="Leave unchanged"
							disabled={clearMinimumSeeders}
							aria-invalid={Boolean(fieldErrors.minimumSeeders)}
							bind:value={minimumSeeders}
						/>
						<FieldError message={fieldErrors.minimumSeeders} />
						<Field.Field orientation="horizontal" class="w-auto">
							<Checkbox
								id="bulk-indexer-clear-minimum-seeders"
								checked={clearMinimumSeeders}
								onCheckedChange={(on) => (clearMinimumSeeders = on === true)}
							/>
							<Field.FieldLabel for="bulk-indexer-clear-minimum-seeders" class="font-normal">
								Clear minimum seeders
							</Field.FieldLabel>
						</Field.Field>
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.seedRatio)}>
						<Field.FieldLabel for="bulk-indexer-seed-ratio">Seed ratio</Field.FieldLabel>
						<Input
							id="bulk-indexer-seed-ratio"
							type="number"
							min={0}
							step="any"
							placeholder="Leave unchanged"
							disabled={clearSeedRatio}
							aria-invalid={Boolean(fieldErrors.seedRatio)}
							bind:value={seedRatio}
						/>
						<FieldError message={fieldErrors.seedRatio} />
						<Field.Field orientation="horizontal" class="w-auto">
							<Checkbox
								id="bulk-indexer-clear-seed-ratio"
								checked={clearSeedRatio}
								onCheckedChange={(on) => (clearSeedRatio = on === true)}
							/>
							<Field.FieldLabel for="bulk-indexer-clear-seed-ratio" class="font-normal">
								Clear seed ratio
							</Field.FieldLabel>
						</Field.Field>
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.seedTimeMinutes)}>
						<Field.FieldLabel for="bulk-indexer-seed-time">Seed time (minutes)</Field.FieldLabel>
						<Input
							id="bulk-indexer-seed-time"
							type="number"
							min={0}
							placeholder="Leave unchanged"
							disabled={clearSeedTimeMinutes}
							aria-invalid={Boolean(fieldErrors.seedTimeMinutes)}
							bind:value={seedTimeMinutes}
						/>
						<FieldError message={fieldErrors.seedTimeMinutes} />
						<Field.Field orientation="horizontal" class="w-auto">
							<Checkbox
								id="bulk-indexer-clear-seed-time"
								checked={clearSeedTimeMinutes}
								onCheckedChange={(on) => (clearSeedTimeMinutes = on === true)}
							/>
							<Field.FieldLabel for="bulk-indexer-clear-seed-time" class="font-normal">
								Clear seed time
							</Field.FieldLabel>
						</Field.Field>
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.seasonPackSeedTimeMinutes)}>
						<Field.FieldLabel for="bulk-indexer-season-pack-seed-time">
							Season pack seed time (minutes)
						</Field.FieldLabel>
						<Input
							id="bulk-indexer-season-pack-seed-time"
							type="number"
							min={0}
							placeholder="Leave unchanged"
							disabled={clearSeasonPackSeedTimeMinutes}
							aria-invalid={Boolean(fieldErrors.seasonPackSeedTimeMinutes)}
							bind:value={seasonPackSeedTimeMinutes}
						/>
						<FieldError message={fieldErrors.seasonPackSeedTimeMinutes} />
						<Field.Field orientation="horizontal" class="w-auto">
							<Checkbox
								id="bulk-indexer-clear-season-pack-seed-time"
								checked={clearSeasonPackSeedTimeMinutes}
								onCheckedChange={(on) => (clearSeasonPackSeedTimeMinutes = on === true)}
							/>
							<Field.FieldLabel
								for="bulk-indexer-clear-season-pack-seed-time"
								class="font-normal"
							>
								Clear season pack seed time
							</Field.FieldLabel>
						</Field.Field>
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.preferMagnet)}>
						<Field.FieldLabel for="bulk-indexer-prefer-magnet">Prefer magnet link</Field.FieldLabel>
						<Select.Root type="single" bind:value={preferMagnet}>
							<Select.Trigger
								id="bulk-indexer-prefer-magnet"
								class="w-full"
								aria-invalid={Boolean(fieldErrors.preferMagnet)}
							>
								{preferMagnet === '' ? 'Leave unchanged' : preferMagnet === 'true' ? 'On' : 'Off'}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									<Select.Item value="" label="Leave unchanged" />
									<Select.Item value="true" label="On" />
									<Select.Item value="false" label="Off" />
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.preferMagnet} />
					</Field.Field>
					<FieldError message={limitsProblem} />
				</Field.FieldSet>

				{#if tags.length > 0}
					<Field.FieldSet data-invalid={Boolean(fieldErrors.addTags)}>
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
					<Field.FieldSet data-invalid={Boolean(fieldErrors.removeTags)}>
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
