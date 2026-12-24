<script lang="ts">
	import { untrack } from 'svelte';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';
	import {
		TASK_NUMBER_FIELDS,
		numberFieldErrors,
		syncDraft,
		taskChanges,
		taskDraftOf,
		type TaskDraft,
		type TaskSettings
	} from '#lib/settings-forms.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['task-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/tasks');
			if (!data) throw new Error(error?.detail ?? 'The automation settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state<TaskDraft>({
		paused: false,
		rssSyncIntervalMinutes: 30,
		missingSearchIntervalHours: 24,
		metadataRefreshIntervalHours: 24,
		subtitleSearchIntervalHours: 24,
		diskScanIntervalHours: 24,
		requestsExpireIntervalHours: 24,
		trashSyncIntervalHours: 24
	});
	let loaded: TaskSettings | null = null;
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const fields = [
		{
			key: 'rssSyncIntervalMinutes',
			label: 'RSS sync interval, in minutes',
			hint: 'How often every enabled indexer is polled for new releases.',
			max: 525600
		},
		{
			key: 'missingSearchIntervalHours',
			label: 'Missing search interval, in hours',
			hint: 'How often wanted movies and episodes are searched.',
			max: 8760
		},
		{
			key: 'metadataRefreshIntervalHours',
			label: 'Metadata refresh interval, in hours',
			hint: 'How often movies and continuing shows are refreshed from TMDB and TVDB.',
			max: 8760
		},
		{
			key: 'subtitleSearchIntervalHours',
			label: 'Subtitle search interval, in hours',
			hint: 'How often missing subtitles are searched.',
			max: 8760
		},
		{
			key: 'diskScanIntervalHours',
			label: 'Disk scan interval, in hours',
			hint: 'How often library folders are scanned for new and removed files.',
			max: 8760
		},
		{
			key: 'requestsExpireIntervalHours',
			label: 'Request expiry interval, in hours',
			hint: 'How often pending requests past their expiry are expired.',
			max: 8760
		},
		{
			key: 'trashSyncIntervalHours',
			label: 'TRaSH guide sync interval, in hours',
			hint: 'How often the TRaSH guide data is downloaded.',
			max: 8760
		}
	] as const;

	$effect(() => {
		const data = settings.data;
		if (!data) return;
		draft = untrack(() => syncDraft(draft, loaded, data, taskDraftOf, taskChanges));
		loaded = data;
	});

	const missingFields = $derived(settings.data ? numberFieldErrors(draft, TASK_NUMBER_FIELDS) : {});
	const hasEmptyNumber = $derived(Object.keys(missingFields).length > 0);
	const body = $derived(settings.data ? taskChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: Partial<TaskDraft>) => {
			const { data, error } = await api.PUT('/api/v1/settings/tasks', { body: patch });
			if (error) throw problemError(error);
			return data;
		},
		onSuccess: (saved) => {
			if (saved) {
				draft = taskDraftOf(saved);
				loaded = saved;
			}
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['paused', ...TASK_NUMBER_FIELDS]
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => {
			queryClient.invalidateQueries({ queryKey: ['task-settings'] });
			queryClient.invalidateQueries({ queryKey: ['tasks'] });
		}
	}));
</script>

<section aria-labelledby="tasks-settings-title">
	<h2 id="tasks-settings-title" class="text-lg font-semibold">Automation</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		Pause automatic searches and RSS during a migration, and set how often the scheduled tasks
		run. A change to an interval applies without a restart.
	</p>

	{#if settings.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if settings.isError}
		<p class="mt-4 text-destructive">{settings.error.message}</p>
	{:else}
		{@const current = settings.data}
		<form
			class="mt-4 grid max-w-2xl gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!dirty || hasEmptyNumber || save.isPending) return;
				save.mutate(body);
			}}
		>
			<div class="grid gap-2">
				<div class="flex items-center gap-2">
					<Switch
						id="tasks-paused"
						disabled={!manage || current.overridden.includes('paused')}
						bind:checked={draft.paused}
					/>
					<Label for="tasks-paused">Pause automatic searches and RSS</Label>
					{#if current.overridden.includes('paused')}
						<Badge variant="secondary">Set by an environment variable</Badge>
					{/if}
				</div>
				<FieldError message={fieldErrors.paused} />
				<p class="text-xs text-muted-foreground">
					While paused, the missing-search task, RSS sync, search on add, failed-download retries
					and compat search commands are skipped. Manual search still runs. The pause is stored in
					the database and survives a restart.
				</p>
			</div>

			<div class="grid gap-4 sm:grid-cols-2">
				{#each fields as field (field.key)}
					<div class="grid gap-2">
						<Label for={`tasks-${field.key}`}>{field.label}</Label>
						<Input
							id={`tasks-${field.key}`}
							type="number"
							step="1"
							min="1"
							max={field.max}
							class="w-32 tabular-nums"
							disabled={!manage || current.overridden.includes(field.key)}
							bind:value={draft[field.key]}
						/>
						<FieldError message={fieldErrors[field.key] ?? missingFields[field.key]} />
						<p class="text-xs text-muted-foreground">{field.hint}</p>
						{#if current.overridden.includes(field.key)}
							<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
						{/if}
					</div>
				{/each}
			</div>

			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" class="w-fit" disabled={!dirty || hasEmptyNumber || save.isPending}>
					Save
				</Button>
			{/if}
		</form>
	{/if}
</section>
