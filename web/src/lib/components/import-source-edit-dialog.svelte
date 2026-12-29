<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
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
	const nameError = $derived(fieldProblems.name || fieldErrors.name);
	const urlError = $derived(fieldProblems.url || fieldErrors.url);
	const apiKeyError = $derived(fieldProblems.apiKey || fieldErrors.apiKey);
	const targetProfileError = $derived(
		fieldProblems.targetQualityProfileId || fieldErrors.targetQualityProfileId
	);
	const remotePathError = $derived(fieldProblems.remotePath || fieldErrors.remotePath);
	const localPathError = $derived(fieldProblems.localPath || fieldErrors.localPath);
	const resourcesError = $derived(fieldProblems.resources || fieldErrors.resources);
	const qualityDefinitionsError = $derived(fieldErrors.importQualityDefinitions);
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
			class="flex flex-col gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem && source) save.mutate({ id: source.id, draft: { ...draft } });
			}}
		>
			<Field.FieldGroup class="gap-4">
				<Field.Field data-invalid={Boolean(nameError)}>
					<Field.FieldLabel for="import-source-name">Name</Field.FieldLabel>
					<Input
						id="import-source-name"
						aria-invalid={Boolean(nameError)}
						bind:value={draft.name}
					/>
					<FieldError message={nameError} />
				</Field.Field>
				<Field.Field data-invalid={Boolean(urlError)}>
					<Field.FieldLabel for="import-source-url">URL</Field.FieldLabel>
					<Input
						id="import-source-url"
						placeholder="http://radarr:7878"
						aria-invalid={Boolean(urlError)}
						bind:value={draft.url}
					/>
					<FieldError message={urlError} />
				</Field.Field>
				<Field.Field data-invalid={Boolean(apiKeyError)}>
					<Field.FieldLabel for="import-source-api-key">API key</Field.FieldLabel>
					<Input
						id="import-source-api-key"
						type="password"
						autocomplete="off"
						class="font-mono"
						placeholder={source?.hasApiKey
							? 'Leave empty to keep the stored key'
							: 'Enter the API key'}
						aria-invalid={Boolean(apiKeyError)}
						aria-describedby={apiKeyHint ? 'import-source-api-key-hint' : undefined}
						bind:value={draft.apiKey}
					/>
					<FieldError message={apiKeyError} />
					{#if apiKeyHint}
						<p id="import-source-api-key-hint" class={apiKeyHintClass}>
							{apiKeyHint}
						</p>
					{/if}
				</Field.Field>
				{#if showTarget}
					<Field.Field>
						<Label class="gap-2 font-normal">
							<Switch
								checked={draft.targetQualityProfileId !== null}
								disabled={profiles.isPending ||
									(availableProfiles.length === 0 && draft.targetQualityProfileId === null)}
								onCheckedChange={setTarget}
							/>
							Give every {mediaWord} one quality profile
						</Label>
					</Field.Field>
					{#if draft.targetQualityProfileId !== null}
						<Field.Field data-invalid={Boolean(targetProfileError)}>
							<Select.Root
								type="single"
								value={String(draft.targetQualityProfileId)}
								onValueChange={(value) => (draft.targetQualityProfileId = Number(value))}
							>
								<Select.Trigger
									id="import-source-target-profile"
									class="w-full"
									aria-label="Quality profile"
									aria-invalid={Boolean(targetProfileError)}
								>
									{availableProfiles.find(
										(profile) => profile.id === draft.targetQualityProfileId
									)?.name ?? `Profile #${draft.targetQualityProfileId}`}
								</Select.Trigger>
								<Select.Content>
									<Select.Group>
										{#each availableProfiles as profile (profile.id)}
											<Select.Item value={String(profile.id)} label={profile.name} />
										{/each}
									</Select.Group>
								</Select.Content>
							</Select.Root>
							<FieldError message={targetProfileError} />
							<Field.Description>
								Its own quality profiles are not imported then.
							</Field.Description>
						</Field.Field>
					{/if}
					{#if profiles.isError}
						<p role="alert" class="text-sm text-destructive">{profiles.error.message}</p>
					{/if}
					<Field.Field>
						<Label class="gap-2 font-normal">
							<Switch
								checked={draft.usePaths}
								onCheckedChange={(on) => (draft.usePaths = on)}
							/>
							The source sees the files under another path
						</Label>
					</Field.Field>
					{#if draft.usePaths}
						<div class="grid gap-4 sm:grid-cols-2">
							<Field.Field data-invalid={Boolean(remotePathError)}>
								<Field.FieldLabel for="import-source-remote-path">
									Path on the source
								</Field.FieldLabel>
								<Input
									id="import-source-remote-path"
									placeholder={kind === 'sonarr' ? '/tv' : '/movies'}
									aria-invalid={Boolean(remotePathError)}
									bind:value={draft.remotePath}
								/>
								<FieldError message={remotePathError} />
							</Field.Field>
							<Field.Field data-invalid={Boolean(localPathError)}>
								<Field.FieldLabel for="import-source-local-path">
									Path on this machine
								</Field.FieldLabel>
								<Input
									id="import-source-local-path"
									placeholder={kind === 'sonarr' ? 'D:\\TV' : 'D:\\Movies'}
									aria-invalid={Boolean(localPathError)}
									bind:value={draft.localPath}
								/>
								<FieldError message={localPathError} />
							</Field.Field>
						</div>
					{/if}
				{/if}
				<Field.FieldSet>
					<Field.FieldLegend variant="label">Resources</Field.FieldLegend>
					<Field.Description>
						{#if kind === 'prowlarr'}
							A Prowlarr source imports indexers only.
						{:else}
							{kind === 'sonarr' ? 'Series' : 'Movies'} need root folders and, unless you choose one
							target profile, quality profiles.
						{/if}
					</Field.Description>
					<Field.Field data-invalid={Boolean(resourcesError)}>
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
										aria-invalid={Boolean(resourcesError)}
										onCheckedChange={(on) => toggle(group.value, on === true)}
									/>
									{group.label}
								</Label>
							{/each}
						</div>
						<FieldError message={resourcesError} />
					</Field.Field>
				</Field.FieldSet>
				{#if showDefinitions}
					<Field.Field data-invalid={Boolean(qualityDefinitionsError)}>
						<Label class="gap-2 font-normal">
							<Switch
								bind:checked={draft.importQualityDefinitions}
								aria-invalid={Boolean(qualityDefinitionsError)}
							/>
							Apply the source's quality sizes to the global limits
						</Label>
						<FieldError message={qualityDefinitionsError} />
					</Field.Field>
				{/if}
			</Field.FieldGroup>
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
