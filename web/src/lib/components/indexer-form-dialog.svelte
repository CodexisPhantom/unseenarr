<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import {
		createRequestBody,
		draftOf,
		draftProblem,
		INDEXER_KINDS,
		INDEXER_LIMIT_PERIODS,
		SEED_RULES,
		indexerKindLabel,
		indexerUrlPlaceholder,
		isIndexerKind,
		isSeedRule,
		limitPeriodLabel,
		requestBody,
		type Draft,
		type Indexer
	} from '#lib/indexers.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import type { Proxy } from '#lib/proxy.js';
	import type { Tag } from '#lib/tags.js';

	let {
		open = $bindable(false),
		indexer,
		tags = [],
		proxies = []
	}: {
		open: boolean;
		indexer: Indexer | null;
		tags?: readonly Tag[];
		proxies?: readonly Proxy[];
	} = $props();

	let draft = $state<Draft>(draftOf(null));
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const queryClient = useQueryClient();

	// Start from the indexer being edited, or from a new one.
	$effect(() => {
		if (!open) return;
		draft = draftOf(indexer);
		failure = '';
		fieldErrors = {};
	});

	const problem = $derived(draftProblem(draft, indexer !== null));
	const proxyValue = $derived(draft.proxyId === null ? 'none' : String(draft.proxyId));
	const proxyOptions = $derived([
		{ value: 'none', label: 'No proxy' },
		...proxies.map((proxy) => ({ value: String(proxy.id), label: proxy.name })),
		...(draft.proxyId !== null && !proxies.some((proxy) => proxy.id === draft.proxyId)
			? [{ value: String(draft.proxyId), label: `Proxy #${draft.proxyId}` }]
			: [])
	]);

	function toggleTag(id: number, on: boolean) {
		draft.tags = on
			? [...draft.tags.filter((tagId) => tagId !== id), id]
			: draft.tags.filter((tagId) => tagId !== id);
	}

	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = indexer
				? await api.PATCH('/api/v1/indexers/{id}', {
						params: { path: { id: indexer.id } },
						body: requestBody(draft)
					})
				: await api.POST('/api/v1/indexers', {
						// `draftProblem` guarantees a key for a new indexer.
						body: createRequestBody(draft)
					});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			void queryClient.invalidateQueries({ queryKey: ['indexer-statistics'] });
			await queryClient.invalidateQueries({ queryKey: ['indexers'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: [
					'name',
					'kind',
					'url',
					'apiKey',
					'categories',
					'tvCategories',
					'tags',
					'priority',
					'proxyId',
					'minimumDelaySeconds',
					'queryLimit',
					'queryLimitPeriod',
					'grabLimit',
					'grabLimitPeriod',
					'requestTimeoutSeconds',
					'minimumSeeders',
					'seedRatio',
					'seedTimeMinutes',
					'seasonPackSeedTimeMinutes',
					'seedRule',
					'preferMagnet',
					'enableRss',
					'enableAutomaticSearch',
					'enableInteractiveSearch',
					'enableCrossSeed'
				]
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>{indexer ? `Edit ${indexer.name}` : 'New indexer'}</Dialog.Title>
			<Dialog.Description>
				A Torznab (torrent) or Newznab (Usenet) indexer. Save it, then use Test to check the
				address and the key.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem) save.mutate();
			}}
		>
			<div class="grid gap-4 sm:grid-cols-2">
				<div class="grid gap-2">
					<Label for="indexer-name">Name</Label>
					<Input id="indexer-name" required maxlength={64} bind:value={draft.name} />
					<FieldError message={fieldErrors.name} />
				</div>
				<div class="grid gap-2">
					<Label for="indexer-kind">Kind</Label>
					{#if indexer}
						<Input id="indexer-kind" value={indexerKindLabel(indexer.kind)} disabled />
					{:else}
						<Select.Root
							type="single"
							value={draft.kind}
							onValueChange={(value) => {
								if (isIndexerKind(value)) {
									draft.kind = value;
									if (value === 'newznab') draft.enableCrossSeed = false;
								}
							}}
						>
							<Select.Trigger id="indexer-kind" class="w-full">
								{indexerKindLabel(draft.kind)}
							</Select.Trigger>
							<Select.Content>
								{#each INDEXER_KINDS as option (option.value)}
									<Select.Item value={option.value} label={option.label} />
								{/each}
							</Select.Content>
						</Select.Root>
					{/if}
					<FieldError message={fieldErrors.kind} />
				</div>
			</div>
			<div class="grid gap-2">
				<Label for="indexer-url">{indexerKindLabel(draft.kind)} URL</Label>
				<Input
					id="indexer-url"
					required
					type="url"
					placeholder={indexerUrlPlaceholder(draft.kind)}
					bind:value={draft.url}
				/>
				<FieldError message={fieldErrors.url} />
			</div>
			<div class="grid gap-2">
				<Label for="indexer-api-key">API key</Label>
				<Input
					id="indexer-api-key"
					type="password"
					autocomplete="off"
					required={!indexer}
					placeholder={indexer?.hasApiKey ? 'Unchanged' : ''}
					class="font-mono"
					bind:value={draft.apiKey}
				/>
				<FieldError message={fieldErrors.apiKey} />
				{#if indexer?.hasApiKey}
					<p class="text-xs text-muted-foreground">
						The stored key is unchanged. Type a new key to replace it.
					</p>
				{/if}
			</div>
			{#if indexer?.apiKeyMustBeReentered}
				<p class="text-sm text-destructive">The stored API key cannot be read. Enter it again.</p>
			{/if}
			<div class="grid gap-4 sm:grid-cols-2">
				<div class="grid gap-2">
					<Label for="indexer-categories">Categories</Label>
					<Input
						id="indexer-categories"
						placeholder="2000, 2040"
						class="font-mono"
						bind:value={draft.categories}
					/>
					<FieldError message={fieldErrors.categories} />
					<p class="text-xs text-muted-foreground">
						{indexerKindLabel(draft.kind)} ids. 2000 is movies.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-tv-categories">TV categories</Label>
					<Input
						id="indexer-tv-categories"
						placeholder="5000"
						class="font-mono"
						bind:value={draft.tvCategories}
					/>
					<FieldError message={fieldErrors.tvCategories} />
					<p class="text-xs text-muted-foreground">
						{indexerKindLabel(draft.kind)} ids for shows. Empty uses the categories above.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-priority">Priority</Label>
					<Input
						id="indexer-priority"
						type="number"
						min={1}
						max={50}
						required
						bind:value={draft.priority}
					/>
					<FieldError message={fieldErrors.priority} />
					<p class="text-xs text-muted-foreground">1 to 50. The lower number wins a tie.</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-minimum-delay">Minimum delay (seconds)</Label>
					<Input
						id="indexer-minimum-delay"
						type="number"
						min={0}
						max={86400}
						required
						bind:value={draft.minimumDelaySeconds}
					/>
					<FieldError message={fieldErrors.minimumDelaySeconds} />
					<p class="text-xs text-muted-foreground">
						Seconds between requests to this indexer, 0 to 86400. Also floors the wait after a
						failure; 0 adds no delay.
					</p>
				</div>
			</div>
			<div class="grid gap-4 sm:grid-cols-2">
				<div class="grid gap-2">
					<Label for="indexer-query-limit">Query limit</Label>
					<Input
						id="indexer-query-limit"
						type="number"
						min={0}
						max={1000000}
						required
						bind:value={draft.queryLimit}
					/>
					<FieldError message={fieldErrors.queryLimit} />
					<p class="text-xs text-muted-foreground">
						Maximum queries per period. 0 means no limit. One query counts an Unseenarr operation (a search with its extra requests, an RSS sync or a test), not each tracker request.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-query-limit-period">Query limit period</Label>
					<Select.Root
						type="single"
						bind:value={draft.queryLimitPeriod}
					>
						<Select.Trigger id="indexer-query-limit-period" class="w-full">
							{limitPeriodLabel(draft.queryLimitPeriod)}
						</Select.Trigger>
						<Select.Content>
							{#each INDEXER_LIMIT_PERIODS as option (option.value)}
								<Select.Item value={option.value} label={option.label} />
							{/each}
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.queryLimitPeriod} />
					<p class="text-xs text-muted-foreground">
						The window the query limit counts over.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-grab-limit">Grab limit</Label>
					<Input
						id="indexer-grab-limit"
						type="number"
						min={0}
						max={1000000}
						required
						bind:value={draft.grabLimit}
					/>
					<FieldError message={fieldErrors.grabLimit} />
					<p class="text-xs text-muted-foreground">
						Maximum grabs per period. 0 means no limit. One grab counts one release sent to a download client.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-grab-limit-period">Grab limit period</Label>
					<Select.Root
						type="single"
						bind:value={draft.grabLimitPeriod}
					>
						<Select.Trigger id="indexer-grab-limit-period" class="w-full">
							{limitPeriodLabel(draft.grabLimitPeriod)}
						</Select.Trigger>
						<Select.Content>
							{#each INDEXER_LIMIT_PERIODS as option (option.value)}
								<Select.Item value={option.value} label={option.label} />
							{/each}
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.grabLimitPeriod} />
					<p class="text-xs text-muted-foreground">
						The window the grab limit counts over.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-request-timeout">Request timeout (seconds)</Label>
					<Input
						id="indexer-request-timeout"
						type="number"
						min={1}
						max={300}
						required
						bind:value={draft.requestTimeoutSeconds}
					/>
					<FieldError message={fieldErrors.requestTimeoutSeconds} />
					<p class="text-xs text-muted-foreground">
						Seconds before a request to this indexer is given up, 1 to 300.
					</p>
				</div>
			</div>
			<fieldset class="grid gap-4 sm:grid-cols-2">
				<legend class="mb-1 text-sm font-medium">Seed goals</legend>
				<div class="grid gap-2">
					<Label for="indexer-minimum-seeders">Minimum seeders</Label>
					<Input
						id="indexer-minimum-seeders"
						type="number"
						min={0}
						step={1}
						placeholder="Search setting"
						bind:value={draft.minimumSeeders}
					/>
					<FieldError message={fieldErrors.minimumSeeders} />
					<p class="text-xs text-muted-foreground">
						Reject torrents with fewer seeders. Empty uses the search setting; 0 turns the check
						off for this indexer.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-seed-ratio">Seed ratio</Label>
					<Input
						id="indexer-seed-ratio"
						type="number"
						min={0}
						step="any"
						placeholder="Client default"
						bind:value={draft.seedRatio}
					/>
					<FieldError message={fieldErrors.seedRatio} />
					<p class="text-xs text-muted-foreground">
						Stop seeding at this ratio. Empty keeps the download client's global rule.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-seed-time">Seed time (minutes)</Label>
					<Input
						id="indexer-seed-time"
						type="number"
						min={0}
						step={1}
						placeholder="Client default"
						bind:value={draft.seedTimeMinutes}
					/>
					<FieldError message={fieldErrors.seedTimeMinutes} />
					<p class="text-xs text-muted-foreground">
						Stop seeding after this many minutes. Empty keeps the download client's global rule.
					</p>
				</div>
				<div class="grid gap-2">
					<Label for="indexer-season-pack-seed-time">Season pack seed time (minutes)</Label>
					<Input
						id="indexer-season-pack-seed-time"
						type="number"
						min={0}
						step={1}
						placeholder="Seed time"
						bind:value={draft.seasonPackSeedTimeMinutes}
					/>
					<FieldError message={fieldErrors.seasonPackSeedTimeMinutes} />
					<p class="text-xs text-muted-foreground">
						Use this seed time for season packs. Empty uses the seed time above.
					</p>
				</div>
				<Field.FieldGroup class="gap-2">
					<Field.Field class="gap-2">
						<Field.FieldLabel for="indexer-seed-rule">Seed obligation rule</Field.FieldLabel>
						<Select.Root
							type="single"
							value={draft.seedRule}
							onValueChange={(value) => {
								if (isSeedRule(value)) draft.seedRule = value;
							}}
						>
							<Select.Trigger id="indexer-seed-rule" class="w-full">
								{SEED_RULES.find((option) => option.value === draft.seedRule)?.label ??
									'Both ratio and time'}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									{#each SEED_RULES as option (option.value)}
										<Select.Item value={option.value} label={option.label}>
											{option.label}
										</Select.Item>
									{/each}
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.seedRule} />
						<Field.Description class="text-xs">
							Require both the seed ratio and the time, or either one alone.
						</Field.Description>
					</Field.Field>
				</Field.FieldGroup>
			</fieldset>
			{#if tags.length > 0}
				<fieldset class="grid gap-2">
					<legend class="mb-1 text-sm font-medium">Tags</legend>
					{#each tags as tag (tag.id)}
						<Label class="gap-2 font-normal">
							<Checkbox
								checked={draft.tags.includes(tag.id)}
								onCheckedChange={(on) => toggleTag(tag.id, on === true)}
							/>
							{tag.label}
						</Label>
					{/each}
					<FieldError message={fieldErrors.tags} />
					<p class="text-xs text-muted-foreground">
						An indexer without tags is used for every movie and show. With tags, it is used only
						for items that share a tag.
					</p>
				</fieldset>
			{/if}
			<div class="grid gap-3">
				<div class="flex items-center justify-between gap-4">
					<div class="grid gap-0.5">
						<Label for="indexer-enabled">Enabled</Label>
						<p id="indexer-enabled-description" class="text-xs text-muted-foreground">
							Turn off to stop all requests to this indexer.
						</p>
					</div>
					<Switch
						id="indexer-enabled"
						aria-describedby="indexer-enabled-description"
						bind:checked={draft.enabled}
					/>
				</div>
				<div class="flex items-center justify-between gap-4">
					<div class="grid gap-0.5">
						<Label for="indexer-enable-rss">RSS sync</Label>
						<p id="indexer-enable-rss-description" class="text-xs text-muted-foreground">
							Fetch releases during RSS sync.
						</p>
					</div>
					<Switch
						id="indexer-enable-rss"
						aria-describedby="indexer-enable-rss-description"
						bind:checked={draft.enableRss}
					/>
				</div>
				<FieldError message={fieldErrors.enableRss} />
				<div class="flex items-center justify-between gap-4">
					<div class="grid gap-0.5">
						<Label for="indexer-enable-automatic">Automatic search</Label>
						<p
							id="indexer-enable-automatic-description"
							class="text-xs text-muted-foreground"
						>
							Search missing titles, new adds and failed downloads.
						</p>
					</div>
					<Switch
						id="indexer-enable-automatic"
						aria-describedby="indexer-enable-automatic-description"
						bind:checked={draft.enableAutomaticSearch}
					/>
				</div>
				<FieldError message={fieldErrors.enableAutomaticSearch} />
				<div class="flex items-center justify-between gap-4">
					<div class="grid gap-0.5">
						<Label for="indexer-enable-interactive">Interactive search</Label>
						<p id="indexer-enable-interactive-description" class="text-xs text-muted-foreground">
							Show releases in manual search.
						</p>
					</div>
					<Switch
						id="indexer-enable-interactive"
						aria-describedby="indexer-enable-interactive-description"
						bind:checked={draft.enableInteractiveSearch}
					/>
				</div>
				<FieldError message={fieldErrors.enableInteractiveSearch} />
				{#if draft.kind !== 'newznab'}
					<div class="flex items-center justify-between gap-4">
						<div class="grid gap-0.5">
							<Label for="indexer-enable-cross-seed">Cross-seed</Label>
							<p id="indexer-enable-cross-seed-description" class="text-xs text-muted-foreground">
								Search this indexer for releases of completed downloads to seed there.
							</p>
						</div>
						<Switch
							id="indexer-enable-cross-seed"
							aria-describedby="indexer-enable-cross-seed-description"
							bind:checked={draft.enableCrossSeed}
						/>
					</div>
					<FieldError message={fieldErrors.enableCrossSeed} />
				{/if}
				<div class="flex items-center justify-between gap-4">
					<div class="grid gap-0.5">
						<Label for="indexer-prefer-magnet">Prefer magnet link</Label>
						<p id="indexer-prefer-magnet-description" class="text-xs text-muted-foreground">
							Add a magnet link when a release has both a magnet and a torrent file.
						</p>
					</div>
					<Switch
						id="indexer-prefer-magnet"
						aria-describedby="indexer-prefer-magnet-description"
						bind:checked={draft.preferMagnet}
					/>
				</div>
				<FieldError message={fieldErrors.preferMagnet} />
				<div class="grid gap-2">
					<Label for="indexer-proxy">Proxy</Label>
					<Select.Root
						type="single"
						value={proxyValue}
						onValueChange={(value) => {
							if (value === 'none') {
								draft.proxyId = null;
							} else {
								const id = Number(value);
								if (Number.isInteger(id)) draft.proxyId = id;
							}
						}}
					>
						<Select.Trigger id="indexer-proxy" class="w-full">
							{proxyOptions.find((option) => option.value === proxyValue)?.label ?? 'No proxy'}
						</Select.Trigger>
						<Select.Content>
							{#each proxyOptions as option (option.value)}
								<Select.Item value={option.value} label={option.label} />
							{/each}
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.proxyId} />
					<p class="text-xs text-muted-foreground">
						The proxy for requests to this indexer. No proxy connects directly.
					</p>
				</div>
			</div>
			{#if failure || problem}
				<p role="alert" class="text-sm text-destructive">{failure || problem}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending || problem !== ''}>Save</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
