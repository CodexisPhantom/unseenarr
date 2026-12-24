<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	const manage = $derived(session.can('settings:manage'));

	const settings = createQuery(() => ({
		queryKey: ['recycle-bin-settings'],
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/recycle-bin');
			if (!data) throw new Error(error?.detail ?? 'The recycle bin settings could not be loaded.');
			return data;
		}
	}));

	let draft = $state({ path: '', retentionDays: 7, cleanupIntervalHours: 24 });
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	$effect(() => {
		if (settings.data) {
			draft = {
				path: settings.data.path,
				retentionDays: settings.data.retentionDays,
				cleanupIntervalHours: settings.data.cleanupIntervalHours
			};
		}
	});

	type RecycleBinPatch = {
		path?: string;
		retentionDays?: number;
		cleanupIntervalHours?: number;
	};

	/** An emptied number input binds as `null`: it is not a change. */
	function changed(value: unknown, saved: number): value is number {
		return typeof value === 'number' && Number.isFinite(value) && value !== saved;
	}

	/** Only changed fields, never one an environment variable sets. */
	function changes(
		draft: { path: string; retentionDays: number; cleanupIntervalHours: number },
		current: {
			path: string;
			retentionDays: number;
			cleanupIntervalHours: number;
			overridden: string[];
		}
	): RecycleBinPatch {
		const body: RecycleBinPatch = {};
		if (draft.path !== current.path && !current.overridden.includes('path')) {
			body.path = draft.path;
		}
		const retentionDays = draft.retentionDays;
		if (
			changed(retentionDays, current.retentionDays) &&
			!current.overridden.includes('retentionDays')
		) {
			body.retentionDays = retentionDays;
		}
		const cleanupIntervalHours = draft.cleanupIntervalHours;
		if (
			changed(cleanupIntervalHours, current.cleanupIntervalHours) &&
			!current.overridden.includes('cleanupIntervalHours')
		) {
			body.cleanupIntervalHours = cleanupIntervalHours;
		}
		return body;
	}

	const body = $derived(settings.data ? changes(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: {
			path?: string;
			retentionDays?: number;
			cleanupIntervalHours?: number;
		}) => {
			const { error } = await api.PUT('/api/v1/settings/recycle-bin', { body: patch });
			if (error) throw problemError(error);
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['path', 'retentionDays', 'cleanupIntervalHours']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['recycle-bin-settings'] })
	}));
</script>

<section aria-labelledby="recycle-bin-title">
	<h2 id="recycle-bin-title" class="text-lg font-semibold">Recycle bin</h2>
	<p class="mt-1 text-sm text-muted-foreground">
		Replaced and deleted files move into this folder instead of being erased. Leave it empty to
		delete them as before.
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
				if (dirty) save.mutate(body);
			}}
		>
			<div class="grid gap-2">
				<Label for="recycle-bin-path">Folder</Label>
				<Input
					id="recycle-bin-path"
					placeholder="Empty: delete files"
					disabled={!manage || current.overridden.includes('path')}
					bind:value={draft.path}
				/>
				<FieldError message={fieldErrors.path} />
				{#if current.overridden.includes('path')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="recycle-bin-retention">Keep for, in days</Label>
				<Input
					id="recycle-bin-retention"
					type="number"
					min="1"
					max="3650"
					disabled={!manage || current.overridden.includes('retentionDays')}
					bind:value={draft.retentionDays}
				/>
				<FieldError message={fieldErrors.retentionDays} />
				<p class="text-sm text-muted-foreground">Files in the bin are permanently deleted after this many days</p>
				{#if current.overridden.includes('retentionDays')}
					<Badge variant="secondary">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="recycle-bin-cleanup">Cleanup interval, in hours</Label>
				<Input
					id="recycle-bin-cleanup"
					type="number"
					min="1"
					max="8760"
					disabled={!manage || current.overridden.includes('cleanupIntervalHours')}
					bind:value={draft.cleanupIntervalHours}
				/>
				<FieldError message={fieldErrors.cleanupIntervalHours} />
				{#if current.overridden.includes('cleanupIntervalHours')}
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
