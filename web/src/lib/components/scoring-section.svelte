<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { protocolPreferences } from '#lib/profiles.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['scoring-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/scoring');
			if (!data) throw new Error(error?.detail ?? 'The scoring settings could not be loaded.');
			return data;
		}
	}));

	let draftPreference = $state('none');
	let draftRetention = $state<number | null>(0);
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		if (settings.data) {
			draftPreference = settings.data.protocolPreference;
			draftRetention = settings.data.retentionDays;
		}
	});

	/** An emptied number input binds as `null`: it is not a change. */
	function changedNumber(value: unknown, saved: number): value is number {
		return typeof value === 'number' && Number.isFinite(value) && value !== saved;
	}

	const dirty = $derived(
		settings.data
			? draftPreference !== settings.data.protocolPreference ||
					changedNumber(draftRetention, settings.data.retentionDays)
			: false
	);
	const preferenceLabel = $derived(
		protocolPreferences.find(([value]) => value === draftPreference)?.[1] ?? draftPreference
	);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: { protocolPreference?: string; retentionDays?: number }) => {
			const { error } = await api.PUT('/api/v1/settings/scoring', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['protocolPreference', 'retentionDays']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['scoring-settings'] })
	}));

	function submit() {
		const current = settings.data;
		if (!current) return;
		const patch: { protocolPreference?: string; retentionDays?: number } = {};
		if (draftPreference !== current.protocolPreference) {
			patch.protocolPreference = draftPreference;
		}
		const retention = draftRetention;
		if (changedNumber(retention, current.retentionDays)) patch.retentionDays = retention;
		if (Object.keys(patch).length > 0) save.mutate(patch);
	}
</script>

<section aria-labelledby="scoring-title">
	<h2 id="scoring-title" class="text-lg font-semibold">Release scoring</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		The download protocol every quality profile uses unless it sets its own, and how old a
		Usenet release may be and still be grabbed. A shorter retention an indexer advertises in
		its caps applies in place of a longer one.
	</p>

	{#if settings.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if settings.isError}
		<p class="mt-4 text-destructive">{settings.error.message}</p>
	{:else}
		{@const current = settings.data}
		<form
			class="mt-4 grid max-w-xl gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				submit();
			}}
		>
			<div class="grid gap-2">
				<Label for="scoring-protocol">Downloads</Label>
				<Select.Root
					type="single"
					value={draftPreference}
					onValueChange={(value) => (draftPreference = value)}
					disabled={!manage || current.overridden.includes('protocolPreference')}
				>
					<Select.Trigger id="scoring-protocol" class="w-full">{preferenceLabel}</Select.Trigger>
					<Select.Content>
						{#each protocolPreferences as [value, label] (value)}
							<Select.Item {value} {label} />
						{/each}
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.protocolPreference} />
				{#if current.overridden.includes('protocolPreference')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="scoring-retention">Oldest Usenet release to grab, in days</Label>
				<Input
					id="scoring-retention"
					type="number"
					min="0"
					max="3650"
					disabled={!manage || current.overridden.includes('retentionDays')}
					bind:value={draftRetention}
				/>
				<FieldError message={fieldErrors.retentionDays} />
				<p class="text-xs text-muted-foreground">
					Zero sets no limit. Torrents are not affected.
				</p>
				{#if current.overridden.includes('retentionDays')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			{#if manage}
				<Button type="submit" disabled={!dirty || save.isPending}>Save</Button>
			{/if}
		</form>
	{/if}
</section>
