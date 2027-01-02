<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import {
		MAX_SCAN_INTERVAL_HOURS,
		crossSeedDraftOf,
		crossSeedFieldErrors,
		crossSeedSettingsChanges,
		type CrossSeedDraft,
		type CrossSeedSettings
	} from '#lib/cross-seed.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { syncDraft } from '#lib/settings-forms.js';

	const settings = createQuery(() => ({
		queryKey: ['cross-seed-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/cross-seed');
			if (!data) throw new Error(error?.detail ?? 'The cross-seed settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<CrossSeedDraft>({
		enabled: true,
		indexerIds: [],
		categories: '',
		tag: 'cross-seed',
		scanIntervalHours: 6
	});
	let loaded: CrossSeedSettings | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		draft = untrack(() =>
			syncDraft(draft, loaded, data, crossSeedDraftOf, crossSeedSettingsChanges)
		);
		loaded = data;
	});

	const clientErrors = $derived(crossSeedFieldErrors(draft));
	const hasClientErrors = $derived(Object.keys(clientErrors).length > 0);
	const body = $derived(settings.data ? crossSeedSettingsChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	function toggleIndexer(id: number, on: boolean) {
		draft.indexerIds = on
			? [...new Set([...draft.indexerIds, id])]
			: draft.indexerIds.filter((candidate) => candidate !== id);
	}

	function indexerKind(kind: string): string {
		return kind === 'cardigann' ? 'Cardigann' : 'Torznab';
	}

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: ReturnType<typeof crossSeedSettingsChanges>) => {
			const { data, error } = await api.PUT('/api/v1/settings/cross-seed', { body: patch });
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: (saved) => {
			if (saved) {
				draft = crossSeedDraftOf(saved);
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['enabled', 'indexerIds', 'categories', 'tag', 'scanIntervalHours']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => {
			void queryClient.invalidateQueries({ queryKey: ['cross-seed-settings'] });
			void queryClient.invalidateQueries({ queryKey: ['tasks'] });
			void queryClient.invalidateQueries({ queryKey: ['indexers'] });
		}
	}));
</script>

<section aria-labelledby="cross-seed-settings-title">
	<h2 id="cross-seed-settings-title" class="text-lg font-semibold">Settings</h2>
	<p class="mt-1 max-w-3xl text-sm text-muted-foreground">
		Match completed downloads on other trackers and seed the same files there. While the switch
		is off no search or scan starts, and existing cross-seed torrents stay in the client.
	</p>

	{#if settings.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if settings.isError}
		<p role="alert" class="mt-4 text-destructive">{settings.error.message}</p>
	{:else}
		<form
			class="mt-4 max-w-2xl"
			onsubmit={(event) => {
				event.preventDefault();
				if (!dirty || hasClientErrors || save.isPending) return;
				save.mutate(body);
			}}
		>
			<Field.FieldGroup class="gap-4">
				<Field.FieldSet data-invalid={Boolean(fieldErrors.enabled)}>
					<Field.Field orientation="horizontal" class="w-auto">
						<Switch
							id="cross-seed-enabled"
							disabled={settings.data.overridden.includes('enabled')}
							bind:checked={draft.enabled}
						/>
						<Field.FieldLabel for="cross-seed-enabled">Enable cross-seeding</Field.FieldLabel>
					</Field.Field>
					<FieldError message={fieldErrors.enabled} />
					{#if settings.data.overridden.includes('enabled')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.FieldSet>

				<Field.FieldSet data-invalid={Boolean(fieldErrors.indexerIds)}>
					<Field.FieldLegend variant="label">Target indexers</Field.FieldLegend>
					{#if settings.data.indexers.length === 0}
						<Field.Description>
							No Torznab or Cardigann indexer is configured. Add one under Indexers first.
						</Field.Description>
					{:else}
						<div class="flex flex-col gap-2">
							{#each settings.data.indexers as indexer (indexer.id)}
								<Field.Field orientation="horizontal" class="w-auto">
									<Checkbox
										id={`cross-seed-indexer-${indexer.id}`}
										checked={draft.indexerIds.includes(indexer.id)}
										aria-label={`Cross-seed on ${indexer.name}`}
										onCheckedChange={(on) => toggleIndexer(indexer.id, on === true)}
									/>
									<Field.FieldLabel for={`cross-seed-indexer-${indexer.id}`}>
										{indexer.name}
										<span class="text-xs font-normal text-muted-foreground">
											{indexerKind(indexer.kind)}
										</span>
									</Field.FieldLabel>
									{#if !indexer.enabled}
										<Badge variant="secondary">Disabled</Badge>
									{/if}
								</Field.Field>
							{/each}
						</div>
					{/if}
					<FieldError message={fieldErrors.indexerIds} />
					<Field.Description>
						Only enabled Torznab and Cardigann indexers are searched. The indexer the source
						download came from is never a target.
					</Field.Description>
				</Field.FieldSet>

				<Field.Field data-invalid={Boolean(fieldErrors.categories || clientErrors.categories)}>
					<Field.FieldLabel for="cross-seed-categories">Search categories</Field.FieldLabel>
					<Input
						id="cross-seed-categories"
						placeholder="2000, 5000"
						disabled={settings.data.overridden.includes('categories')}
						aria-invalid={Boolean(fieldErrors.categories || clientErrors.categories)}
						bind:value={draft.categories}
					/>
					<FieldError message={fieldErrors.categories ?? clientErrors.categories} />
					<Field.Description>
						Comma-separated Torznab or Newznab category ids. Leave empty to use each target
						indexer's own categories.
					</Field.Description>
					{#if settings.data.overridden.includes('categories')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.Field>

				<Field.Field data-invalid={Boolean(fieldErrors.tag || clientErrors.tag)}>
					<Field.FieldLabel for="cross-seed-tag">Tag</Field.FieldLabel>
					<Input
						id="cross-seed-tag"
						disabled={settings.data.overridden.includes('tag')}
						aria-invalid={Boolean(fieldErrors.tag || clientErrors.tag)}
						bind:value={draft.tag}
					/>
					<FieldError message={fieldErrors.tag ?? clientErrors.tag} />
					<Field.Description>
						The qBittorrent tag put on a torrent added as a cross-seed.
					</Field.Description>
					{#if settings.data.overridden.includes('tag')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.Field>

				<Field.Field
					data-invalid={Boolean(fieldErrors.scanIntervalHours || clientErrors.scanIntervalHours)}
				>
					<Field.FieldLabel for="cross-seed-scan-interval">
						Scan interval, in hours
					</Field.FieldLabel>
					<Input
						id="cross-seed-scan-interval"
						type="number"
						step="1"
						min="1"
						max={MAX_SCAN_INTERVAL_HOURS}
						class="w-32 tabular-nums"
						disabled={settings.data.overridden.includes('scanIntervalHours')}
						aria-invalid={Boolean(
							fieldErrors.scanIntervalHours || clientErrors.scanIntervalHours
						)}
						bind:value={draft.scanIntervalHours}
					/>
					<FieldError
						message={fieldErrors.scanIntervalHours ?? clientErrors.scanIntervalHours}
					/>
					<Field.Description>
						How often the scheduled scan checks completed downloads that have not been scanned
						recently. A change applies without a restart.
					</Field.Description>
					{#if settings.data.overridden.includes('scanIntervalHours')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</Field.Field>
			</Field.FieldGroup>

			{#if failure}
				<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
			{/if}
			<Button type="submit" class="mt-4" disabled={!dirty || hasClientErrors || save.isPending}>
				{save.isPending ? 'Saving…' : 'Save'}
			</Button>
		</form>
	{/if}
</section>
