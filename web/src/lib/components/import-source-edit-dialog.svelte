<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import {
		draftErrors,
		draftOf,
		draftProblem,
		patchBody,
		resourceDisabled,
		resourceGroupsFor,
		toggleResource,
		type Draft,
		type ImportSource
	} from '#lib/import-sources.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { qualityProfilesForKind } from '#lib/root-folders.js';

	let {
		open = $bindable(false),
		source,
		onsaved
	}: { open: boolean; source: ImportSource | null; onsaved?: () => void } = $props();

	let draft = $state<Draft>(draftOf(null));
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const queryClient = useQueryClient();

	const profiles = createQuery(() => ({
		queryKey: ['quality-profiles'],
		enabled: open && source !== null && source.kind !== 'prowlarr',
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/quality-profiles');
			if (!data) throw new Error(error?.detail ?? 'The quality profiles could not be loaded.');
			return data;
		}
	}));

	const kind = $derived(source?.kind ?? 'radarr');
	const mediaWord = $derived(kind === 'sonarr' ? 'show' : 'movie');
	const showTarget = $derived(kind === 'radarr' || kind === 'sonarr');
	const showDefinitions = $derived(kind === 'radarr');
	const groups = $derived(resourceGroupsFor(kind));
	const availableProfiles = $derived(
		qualityProfilesForKind(profiles.data ?? [], kind === 'sonarr' ? 'show' : 'movie')
	);

	// Start from the source being edited.
	$effect(() => {
		if (!open) return;
		draft = draftOf(source);
		failure = '';
		fieldErrors = {};
	});

	const fieldProblems = $derived(draftErrors(draft, source));
	const problem = $derived(draftProblem(draft, source));
	const urlChanged = $derived(source !== null && draft.url.trim() !== source.url.trim());
	const apiKeyHint = $derived(
		urlChanged
			? source?.apiKeyMustBeReentered
				? 'The stored API key cannot be read. Enter it again to change the URL.'
				: 'Changing the URL requires entering the API key again.'
			: source?.apiKeyMustBeReentered
				? 'The stored API key cannot be read. Enter it again.'
				: source?.hasApiKey
					? 'The stored key is unchanged. Type a new key to replace it.'
					: ''
	);
	const apiKeyHintClass = $derived(
		urlChanged || source?.apiKeyMustBeReentered
			? 'text-sm text-destructive'
			: 'text-xs text-muted-foreground'
	);

	function setTarget(on: boolean) {
		if (!on) {
			draft.targetQualityProfileId = null;
			const media = kind === 'radarr' ? 'movies' : kind === 'sonarr' ? 'series' : null;
			if (media && draft.resources.includes(media) && !draft.resources.includes('qualityProfiles')) {
				draft.resources = [...draft.resources, 'qualityProfiles'];
			}
			return;
		}
		if (draft.targetQualityProfileId === null) {
			draft.targetQualityProfileId = availableProfiles[0]?.id ?? null;
		}
	}

	function toggle(group: string, on: boolean) {
		draft.resources = toggleResource(
			kind,
			draft.resources,
			group,
			on,
			draft.targetQualityProfileId !== null
		);
	}

	interface SaveInput {
		id: number;
		draft: Draft;
	}

	const save = createMutation(() => ({
		mutationFn: async ({ id, draft }: SaveInput) => {
			const { error } = await api.PATCH('/api/v1/import-sources/{id}', {
				params: { path: { id } },
				body: patchBody(draft)
			});
			if (error) throw problemError(error);
		},
		onSuccess: async (_data, { id }) => {
			await queryClient.invalidateQueries({ queryKey: ['import-sources'] });
			if (!open || source?.id !== id) return;
			onsaved?.();
			open = false;
		},
		onError: (error, { id }) => {
			if (!open || source?.id !== id) return;
			const applied = applyError(error, {
				fields: [
					'name',
					'url',
					'apiKey',
					'targetQualityProfileId',
					'remotePath',
					'localPath',
					'resources',
					'importQualityDefinitions'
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
			<Dialog.Title>{source ? `Edit ${source.name}` : 'Edit import source'}</Dialog.Title>
			<Dialog.Description>
				Change the name, URL, API key and import settings. The source keeps its id, position and
				import map.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem && source) save.mutate({ id: source.id, draft: { ...draft } });
			}}
		>
			<div class="grid gap-2">
				<Label for="import-source-name">Name</Label>
				<Input id="import-source-name" bind:value={draft.name} />
				<FieldError message={fieldProblems.name || fieldErrors.name} />
			</div>
			<div class="grid gap-2">
				<Label for="import-source-url">URL</Label>
				<Input
					id="import-source-url"
					placeholder="http://radarr:7878"
					bind:value={draft.url}
				/>
				<FieldError message={fieldProblems.url || fieldErrors.url} />
			</div>
			<div class="grid gap-2">
				<Label for="import-source-api-key">API key</Label>
				<Input
					id="import-source-api-key"
					type="password"
					autocomplete="off"
					class="font-mono"
					placeholder={source?.hasApiKey
						? 'Leave empty to keep the stored key'
						: 'Enter the API key'}
					aria-describedby={apiKeyHint ? 'import-source-api-key-hint' : undefined}
					bind:value={draft.apiKey}
				/>
				<FieldError message={fieldProblems.apiKey || fieldErrors.apiKey} />
				{#if apiKeyHint}
					<p id="import-source-api-key-hint" class={apiKeyHintClass}>
						{apiKeyHint}
					</p>
				{/if}
			</div>
			{#if showTarget}
				<div class="grid gap-2">
					<Label class="gap-2 font-normal">
						<Switch
							checked={draft.targetQualityProfileId !== null}
							disabled={profiles.isPending ||
								(availableProfiles.length === 0 && draft.targetQualityProfileId === null)}
							onCheckedChange={setTarget}
						/>
						Give every {mediaWord} one quality profile
					</Label>
					{#if draft.targetQualityProfileId !== null}
						<Select.Root
							type="single"
							value={String(draft.targetQualityProfileId)}
							onValueChange={(value) => (draft.targetQualityProfileId = Number(value))}
						>
							<Select.Trigger
								id="import-source-target-profile"
								class="w-full"
								aria-label="Quality profile"
							>
								{availableProfiles.find(
									(profile) => profile.id === draft.targetQualityProfileId
								)?.name ?? `Profile #${draft.targetQualityProfileId}`}
							</Select.Trigger>
							<Select.Content>
								{#each availableProfiles as profile (profile.id)}
									<Select.Item value={String(profile.id)} label={profile.name} />
								{/each}
							</Select.Content>
						</Select.Root>
						<FieldError
							message={fieldProblems.targetQualityProfileId ||
								fieldErrors.targetQualityProfileId}
						/>
						<p class="text-xs text-muted-foreground">
							Its own quality profiles are not imported then.
						</p>
					{/if}
					{#if profiles.isError}
						<p role="alert" class="text-sm text-destructive">{profiles.error.message}</p>
					{/if}
				</div>
				<div class="grid gap-2">
					<Label class="gap-2 font-normal">
						<Switch
							checked={draft.usePaths}
							onCheckedChange={(on) => (draft.usePaths = on)}
						/>
						The source sees the files under another path
					</Label>
					{#if draft.usePaths}
						<div class="grid gap-4 sm:grid-cols-2">
							<div class="grid gap-2">
								<Label for="import-source-remote-path">Path on the source</Label>
								<Input
									id="import-source-remote-path"
									placeholder={kind === 'sonarr' ? '/tv' : '/movies'}
									bind:value={draft.remotePath}
								/>
								<FieldError
									message={fieldProblems.remotePath || fieldErrors.remotePath}
								/>
							</div>
							<div class="grid gap-2">
								<Label for="import-source-local-path">Path on this machine</Label>
								<Input
									id="import-source-local-path"
									placeholder={kind === 'sonarr' ? 'D:\\TV' : 'D:\\Movies'}
									bind:value={draft.localPath}
								/>
								<FieldError
									message={fieldProblems.localPath || fieldErrors.localPath}
								/>
							</div>
						</div>
					{/if}
				</div>
			{/if}
			<div class="grid gap-2">
				<Label>Resources</Label>
				{#if kind === 'prowlarr'}
					<p class="text-xs text-muted-foreground">
						A Prowlarr source imports indexers only.
					</p>
				{:else}
					<p class="text-xs text-muted-foreground">
						{kind === 'sonarr' ? 'Series' : 'Movies'} need root folders and, unless you choose one
						target profile, quality profiles.
					</p>
				{/if}
				<div class="grid gap-2 sm:grid-cols-2">
					{#each groups as group (group.value)}
						<Label class="gap-2 font-normal">
							<Checkbox
								checked={draft.resources.includes(group.value)}
								disabled={resourceDisabled(
									kind,
									draft.resources,
									group.value,
									draft.targetQualityProfileId !== null
								)}
								onCheckedChange={(on) => toggle(group.value, on === true)}
							/>
							{group.label}
						</Label>
					{/each}
				</div>
				<FieldError message={fieldProblems.resources || fieldErrors.resources} />
			</div>
			{#if showDefinitions}
				<div class="grid gap-2">
					<Label class="gap-2 font-normal">
						<Switch bind:checked={draft.importQualityDefinitions} />
						Apply the source's quality sizes to the global limits
					</Label>
					<FieldError message={fieldErrors.importQualityDefinitions} />
				</div>
			{/if}
			{#if failure && !problem}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button
					type="button"
					variant="outline"
					disabled={save.isPending}
					onclick={() => (open = false)}
				>
					Cancel
				</Button>
				<Button type="submit" disabled={save.isPending || problem !== ''}>Save</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
