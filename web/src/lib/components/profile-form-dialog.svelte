<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import ProfileItems from '#lib/components/profile-items.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Skeleton } from '#lib/components/ui/skeleton/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import type { CustomFormat } from '#lib/custom-formats.js';
	import {
		cutoffChoices,
		defaultItems,
		defaultTvItems,
		draftOf,
		draftProblem,
		formatScorePayload,
		formatScoresForKind,
		itemId,
		itemName,
		protocolPreferences,
		qualitySizePayload,
		qualitySizeRows,
		resolveCutoff,
		setFormatScore,
		setProfileQualitySize,
		type Draft,
		type ProfileItem,
		type QualityProfile,
		type QualitySizeRow
	} from '#lib/profiles.js';
	import type { QualityDefinition } from '#lib/quality-definitions.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		profile,
		formats = [],
		formatsPending = false,
		formatsError = '',
		qualityDefinitions = { movie: [], show: [] },
		definitionsPending = false,
		definitionsError = ''
	}: {
		open: boolean;
		profile: QualityProfile | null;
		formats?: readonly CustomFormat[];
		formatsPending?: boolean;
		formatsError?: string;
		qualityDefinitions?: Readonly<Record<string, readonly QualityDefinition[]>>;
		definitionsPending?: boolean;
		definitionsError?: string;
	} = $props();

	let draft = $state<Draft>(draftOf(null));
	let formatFilter = $state('');
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});
	let wasOpen = false;
	let loadedProfileId: number | null | undefined;

	const queryClient = useQueryClient();

	// Start from the profile being edited, or a new one, when the dialog opens or the profile
	// changes. While a new profile is open, keep its rows in step with the formats of its kind
	// and keep scores already typed.
	$effect(() => {
		if (!open) {
			wasOpen = false;
			return;
		}
		const profileId = profile?.id ?? null;
		if (!wasOpen || loadedProfileId !== profileId) {
			draft = draftOf(profile, profile === null ? formats : []);
			formatFilter = '';
			failure = '';
			fieldErrors = {};
			loadedProfileId = profileId;
			wasOpen = true;
			return;
		}
		if (profile !== null) return;
		const list = formats;
		untrack(() => {
			const typed = new Map(
				draft.formatScores.map((entry) => [entry.customFormatId, entry.score])
			);
			draft.formatScores = formatScoresForKind(list, draft.mediaKind).map((entry) => ({
				...entry,
				score: typed.get(entry.customFormatId) ?? entry.score
			}));
		});
	});

	const languageChoice = $derived(
		draft.language === 'any' || draft.language === 'original' ? draft.language : 'code'
	);
	const languageChoiceLabel = $derived(
		languageChoice === 'any'
			? 'Any language'
			: languageChoice === 'original'
				? 'Original language'
				: `Specific language (${draft.language || 'no code yet'})`
	);

	function setLanguageChoice(value: string) {
		draft.language = value === 'code' ? 'en' : value;
	}

	const choices = $derived(cutoffChoices(draft.items));
	const problem = $derived(draftProblem(draft));
	const currentDefinitions = $derived(qualityDefinitions[draft.mediaKind] ?? []);
	const sizeRows = $derived(
		qualitySizeRows(draft.items, draft.qualitySizes, currentDefinitions)
	);
	const cutoffLabel = $derived.by(() => {
		const chosen = choices.find((item) => itemId(item) === draft.cutoff);
		return chosen ? itemName(chosen) : 'Choose a cutoff';
	});
	const scoredCount = $derived(draft.formatScores.filter((entry) => entry.score !== 0).length);
	const filteredFormats = $derived.by(() => {
		const query = formatFilter.trim().toLowerCase();
		if (!query) return draft.formatScores;
		return draft.formatScores.filter((entry) => entry.name.toLowerCase().includes(query));
	});

	function setKind(kind: string) {
		draft.mediaKind = kind;
		draft.items = kind === 'show' ? defaultTvItems() : defaultItems();
		draft.cutoff = kind === 'show' ? 7 : resolveCutoff(draft.items, draft.cutoff);
		draft.formatScores = formatScoresForKind(formats, kind);
		draft.qualitySizes = [];
		formatFilter = '';
	}

	function parseSizeInput(value: string): number | null {
		if (value.trim() === '') return null;
		return Number(value);
	}

	function updateSize(
		row: QualitySizeRow,
		field: 'minSize' | 'preferredSize' | 'maxSize',
		value: string
	) {
		const existing = draft.qualitySizes.find((entry) => entry.qualityId === row.qualityId);
		const base = existing ?? {
			qualityId: row.qualityId,
			minSize: row.minSize,
			preferredSize: row.preferredSize,
			maxSize: row.maxSize
		};
		draft.qualitySizes = setProfileQualitySize(draft.qualitySizes, {
			...base,
			[field]: parseSizeInput(value)
		});
	}

	function resetSize(qualityId: number) {
		draft.qualitySizes = draft.qualitySizes.filter((entry) => entry.qualityId !== qualityId);
	}

	function setItems(items: ProfileItem[]) {
		draft.items = items;
		draft.cutoff = resolveCutoff(items, draft.cutoff);
	}

	function parseIntegerInput(value: string): number {
		if (value.trim() === '') return 0;
		return Number(value);
	}

	const save = createMutation(() => ({
		mutationFn: async () => {
			const {
				cutoff,
				name,
				upgradeAllowed,
				items,
				minFormatScore,
				cutoffFormatScore,
				minUpgradeFormatScore,
				language,
				protocolPreference,
				formatScores,
				qualitySizes
			} = draft;
			if (cutoff === null) throw new Error(problem);
			const body = {
				name: name.trim(),
				...(profile ? {} : { mediaKind: draft.mediaKind }),
				upgradeAllowed,
				cutoff,
				items,
				minFormatScore,
				cutoffFormatScore,
				minUpgradeFormatScore,
				language,
				protocolPreference,
				formatScores: formatScorePayload(formatScores),
				qualitySizes: qualitySizePayload(qualitySizes)
			};
			const { error } = profile
				? await api.PATCH('/api/v1/quality-profiles/{id}', {
						params: { path: { id: profile.id } },
						body
					})
				: await api.POST('/api/v1/quality-profiles', { body });
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['quality-profiles'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: [
					'name',
					'mediaKind',
					'protocolPreference',
					'language',
					'cutoff',
					'items',
					'minFormatScore',
					'cutoffFormatScore',
					'minUpgradeFormatScore',
					'formatScores',
					'qualitySizes'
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
			<Dialog.Title>{profile ? `Edit ${profile.name}` : 'New quality profile'}</Dialog.Title>
			<Dialog.Description>
				Order the qualities from lowest to highest and tick the ones this profile accepts.
				Upgrades stop at the cutoff.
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
				<Label for="profile-name">Name</Label>
				<Input id="profile-name" required maxlength={64} bind:value={draft.name} />
				<FieldError message={fieldErrors.name} />
			</div>
			<div class="grid gap-2">
				<Label for="profile-kind">For</Label>
				<Select.Root
					type="single"
					value={draft.mediaKind}
					onValueChange={(value) => setKind(value)}
					disabled={profile !== null}
				>
					<Select.Trigger id="profile-kind" class="w-full">
						{draft.mediaKind === 'show' ? 'TV shows' : 'Movies'}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="movie" label="Movies" />
						<Select.Item value="show" label="TV shows" />
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.mediaKind} />
				{#if profile}
					<p class="text-xs text-muted-foreground">The kind of an existing profile does not change.</p>
				{/if}
			</div>
			<div class="flex items-center justify-between gap-4">
				<Label for="profile-upgrade">Upgrade files until the cutoff</Label>
				<Switch id="profile-upgrade" bind:checked={draft.upgradeAllowed} />
			</div>
			<div class="grid gap-2">
				<Label for="profile-protocol">Downloads</Label>
				<Select.Root
					type="single"
					value={draft.protocolPreference ?? 'inherit'}
					onValueChange={(value) =>
						(draft.protocolPreference = value === 'inherit' ? null : value)}
				>
					<Select.Trigger id="profile-protocol" class="w-full">
						{protocolPreferences.find(([value]) => value === draft.protocolPreference)?.[1] ??
							'Use the global setting'}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="inherit" label="Use the global setting" />
						{#each protocolPreferences as [value, label] (value)}
							<Select.Item {value} {label} />
						{/each}
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.protocolPreference} />
				<p class="text-xs text-muted-foreground">
					Which download protocol this profile accepts and prefers. The global setting in Settings
					applies when this profile uses it.
				</p>
			</div>
			<div class="grid gap-2">
				<Label for="profile-language">Language</Label>
				<Select.Root type="single" value={languageChoice} onValueChange={setLanguageChoice}>
					<Select.Trigger id="profile-language" class="w-full">
						{languageChoiceLabel}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="any" label="Any language" />
						<Select.Item value="original" label="Original language" />
						<Select.Item value="code" label="Specific language" />
					</Select.Content>
				</Select.Root>
				{#if languageChoice === 'code'}
					<Input
						aria-label="Language code"
						placeholder="en"
						maxlength={3}
						bind:value={draft.language}
					/>
				{/if}
				<FieldError message={fieldErrors.language} />
				<p class="text-xs text-muted-foreground">
					Releases in other languages are rejected. A release with no language tag counts as the
					original language.
				</p>
			</div>
			<div class="grid gap-2">
				<Label for="profile-cutoff">Cutoff</Label>
				<Select.Root
					type="single"
					value={draft.cutoff === null ? '' : String(draft.cutoff)}
					onValueChange={(value) => (draft.cutoff = Number(value))}
					disabled={choices.length === 0}
				>
					<Select.Trigger id="profile-cutoff" class="w-full">{cutoffLabel}</Select.Trigger>
					<Select.Content>
						{#each choices as item (itemId(item))}
							<Select.Item value={String(itemId(item))} label={itemName(item)} />
						{/each}
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.cutoff} />
			</div>
			<fieldset class="grid gap-2">
				<legend class="mb-1 text-sm font-medium">Qualities, lowest first</legend>
				<p class="text-xs text-muted-foreground">
					Drag a handle, or focus it and press the up and down arrow keys, to reorder. Select
					qualities to group them as equal, and rename or split a group in its row.
				</p>
				<ProfileItems items={draft.items} cutoff={draft.cutoff} onchange={setItems} />
				<FieldError message={fieldErrors.items} />
			</fieldset>
			<fieldset class="grid gap-3 rounded-md border p-3">
				<legend class="text-sm font-medium">Quality sizes</legend>
				<p class="text-xs text-muted-foreground">
					Megabytes per minute of runtime. A profile size replaces the shared size for that
					quality; qualities without a profile size use the shared size.
				</p>
				{#if definitionsPending && sizeRows.length === 0}
					<div class="grid gap-2" role="status">
						<span class="sr-only">Loading quality sizes…</span>
						<Skeleton class="h-9 w-full" />
						<Skeleton class="h-9 w-full" />
					</div>
				{:else if sizeRows.length === 0}
					<p class="text-xs text-muted-foreground">
						Allow a quality to set its size.
					</p>
				{:else}
					<div class="max-h-64 overflow-y-auto rounded-md border">
						<Table.Root>
							<Table.Header>
								<Table.Row>
									<Table.Head>Quality</Table.Head>
									<Table.Head>Minimum</Table.Head>
									<Table.Head>Preferred</Table.Head>
									<Table.Head>Maximum</Table.Head>
									<Table.Head>Source</Table.Head>
								</Table.Row>
							</Table.Header>
							<Table.Body>
								{#each sizeRows as row (row.qualityId)}
									<Table.Row>
										<Table.Cell class="font-medium">{row.name}</Table.Cell>
										<Table.Cell>
											<Input
												type="number"
												min="0"
												step="any"
												class="w-20"
												aria-label={`Minimum size of ${row.name}`}
												value={row.minSize ?? ''}
												oninput={(event) =>
													updateSize(row, 'minSize', event.currentTarget.value)}
											/>
										</Table.Cell>
										<Table.Cell>
											<Input
												type="number"
												min="0"
												step="any"
												class="w-20"
												placeholder="None"
												aria-label={`Preferred size of ${row.name}`}
												value={row.preferredSize ?? ''}
												oninput={(event) =>
													updateSize(row, 'preferredSize', event.currentTarget.value)}
											/>
										</Table.Cell>
										<Table.Cell>
											<Input
												type="number"
												min="0"
												step="any"
												class="w-20"
												placeholder="No limit"
												aria-label={`Maximum size of ${row.name}`}
												value={row.maxSize ?? ''}
												oninput={(event) =>
													updateSize(row, 'maxSize', event.currentTarget.value)}
											/>
										</Table.Cell>
										<Table.Cell>
											<div class="flex items-center gap-1">
												<Badge variant={row.source === 'profile' ? 'default' : 'secondary'}>
													{row.source === 'profile' ? 'Profile' : 'Shared'}
												</Badge>
												{#if row.source === 'profile'}
													<Button
														type="button"
														variant="ghost"
														size="sm"
														onclick={() => resetSize(row.qualityId)}
													>
														Use shared
													</Button>
												{/if}
											</div>
										</Table.Cell>
									</Table.Row>
								{/each}
							</Table.Body>
						</Table.Root>
					</div>
				{/if}
				{#if definitionsError}
					<p role="alert" class="text-xs text-destructive">{definitionsError}</p>
				{/if}
				<FieldError message={fieldErrors.qualitySizes} />
			</fieldset>
			<fieldset class="grid gap-3 rounded-md border p-3">
				<div class="flex items-center justify-between gap-2">
					<legend class="text-sm font-medium">Custom format scores</legend>
					{#if scoredCount > 0}
						<Button
							type="button"
							variant="ghost"
							size="sm"
							onclick={() => {
								draft.formatScores = draft.formatScores.map((entry) => ({ ...entry, score: 0 }));
							}}
						>
							Reset scores ({scoredCount})
						</Button>
					{/if}
				</div>
				<div class="grid gap-3 sm:grid-cols-3">
					<div class="grid gap-1.5">
						<Label for="profile-min-format-score">Minimum score</Label>
						<Input
							id="profile-min-format-score"
							type="number"
							step="1"
							value={draft.minFormatScore}
							oninput={(event) => {
								draft.minFormatScore = parseIntegerInput(event.currentTarget.value);
							}}
						/>
						<FieldError message={fieldErrors.minFormatScore} />
						<p class="text-xs text-muted-foreground">Reject releases below this.</p>
					</div>
					<div class="grid gap-1.5">
						<Label for="profile-cutoff-format-score">Upgrade until score</Label>
						<Input
							id="profile-cutoff-format-score"
							type="number"
							step="1"
							value={draft.cutoffFormatScore}
							oninput={(event) => {
								draft.cutoffFormatScore = parseIntegerInput(event.currentTarget.value);
							}}
						/>
						<FieldError message={fieldErrors.cutoffFormatScore} />
						<p class="text-xs text-muted-foreground">Stop score upgrades here.</p>
					</div>
					<div class="grid gap-1.5">
						<Label for="profile-min-upgrade-format-score">Minimum gain</Label>
						<Input
							id="profile-min-upgrade-format-score"
							type="number"
							step="1"
							min="1"
							value={draft.minUpgradeFormatScore}
							oninput={(event) => {
								draft.minUpgradeFormatScore = parseIntegerInput(event.currentTarget.value);
							}}
						/>
						<FieldError message={fieldErrors.minUpgradeFormatScore} />
						<p class="text-xs text-muted-foreground">Smallest gain to upgrade.</p>
					</div>
				</div>
				{#if draft.formatScores.length === 0 && formatsPending}
					<div class="grid gap-2" role="status">
						<span class="sr-only">Loading custom formats…</span>
						<Skeleton class="h-9 w-full" />
						<Skeleton class="h-9 w-full" />
						<Skeleton class="h-9 w-full" />
					</div>
				{:else if draft.formatScores.length === 0 && formatsError}
					<p role="alert" class="text-xs text-destructive">{formatsError}</p>
				{:else if draft.formatScores.length === 0}
					<p class="text-xs text-muted-foreground">
						No custom formats yet. Add custom formats to assign scores to this profile.
					</p>
				{:else}
					{#if draft.formatScores.length > 5}
						<Input
							type="search"
							placeholder="Filter custom formats…"
							aria-label="Filter custom formats"
							bind:value={formatFilter}
						/>
					{/if}
					{#if filteredFormats.length === 0}
						<p class="text-xs text-muted-foreground">No custom formats match "{formatFilter}".</p>
					{:else}
						<div class="max-h-56 divide-y overflow-y-auto rounded-md border">
							{#each filteredFormats as entry (entry.customFormatId)}
								<div class="flex items-center justify-between gap-3 px-3 py-2">
									<Label
										for={`cf-score-${entry.customFormatId}`}
										class="min-w-0 flex-1 truncate font-normal"
									>
										{entry.name}
									</Label>
									<Input
										id={`cf-score-${entry.customFormatId}`}
										type="number"
										step="1"
										class="w-24 text-end tabular-nums"
										value={entry.score}
										oninput={(event) => {
											draft.formatScores = setFormatScore(
												draft.formatScores,
												entry.customFormatId,
												parseIntegerInput(event.currentTarget.value)
											);
										}}
									/>
								</div>
							{/each}
						</div>
					{/if}
				{/if}
				<FieldError message={fieldErrors.formatScores} />
			</fieldset>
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
