<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';
	import {
		credentialsRemovalPatch,
		problemMessage,
		settingsChanges,
		settingsDraftOf,
		settingsProblem,
		type SettingsDraft,
		type SubtitleSettings,
		type SubtitleSettingsPatch
	} from '#lib/subtitles.js';

	const read = $derived(session.can('library:read'));
	const manage = $derived(session.can('subtitles:manage'));

	const settings = createQuery(() => ({
		queryKey: ['subtitle-settings'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/settings/subtitles');
			if (!data) throw new Error(problemMessage(error ?? {}));
			// The generated operations share one `get_settings` name across the
			// settings endpoints, so this response is mistyped as the proxy's.
			return data as unknown as SubtitleSettings;
		}
	}));
	const profiles = createQuery(() => ({
		queryKey: ['language-profiles'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/language-profiles');
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		}
	}));

	let draft = $state<SettingsDraft>({
		defaultProfileId: null,
		minimumScore: 60,
		excludeMachineTranslated: true,
		apiKey: '',
		username: '',
		password: ''
	});
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});
	let saved = $state('');

	// Fill the form once the settings arrive, and again after each save.
	$effect(() => {
		if (settings.data) draft = settingsDraftOf(settings.data);
	});

	const body = $derived(settings.data ? settingsChanges(draft, settings.data) : {});
	const dirty = $derived(Object.keys(body).length > 0);
	const problem = $derived(settingsProblem(draft));

	function parseScore(value: string): number {
		return value.trim() === '' ? 0 : Number(value);
	}

	const queryClient = useQueryClient();
	const save = createMutation(() => ({
		mutationFn: async (patch: SubtitleSettingsPatch) => {
			const { data, error } = await api.PUT('/api/v1/settings/subtitles', { body: patch });
			if (!data) throw problemError(error, 'Subtitle settings could not be saved.');
			return data;
		},
		onSuccess: () => {
			failure = '';
			fieldErrors = {};
			saved = 'Subtitle settings saved.';
		},
		onError: (error) => {
			saved = '';
			const applied = applyError(error, {
				fields: [
					'defaultProfileId',
					'minimumScore',
					'excludeMachineTranslated',
					'apiKey',
					'username',
					'password'
				]
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		},
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['subtitle-settings'] })
	}));
</script>

<svelte:head>
	<title>Subtitles · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<h1 class="text-2xl font-semibold">Subtitles</h1>
	<p class="mt-1 text-sm text-muted-foreground">
		New movies get the default language profile. Automatic downloads come from OpenSubtitles and
		must reach the minimum score.
	</p>

	{#if settings.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if settings.isError}
		<p class="mt-4 text-destructive">{settings.error.message}</p>
	{:else}
		{@const current = settings.data}
		{@const storedApiKey = current.hasApiKey && !current.overridden.includes('apiKey')}
		{@const storedCredentials =
			current.hasCredentials &&
			!current.overridden.includes('username') &&
			!current.overridden.includes('password')}
		<form
			class="mt-4 grid max-w-xl gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem) save.mutate(body);
			}}
		>
			<div class="grid gap-2">
				<Label for="subtitles-default-profile">Default language profile</Label>
				<Select.Root
					type="single"
					value={draft.defaultProfileId === null ? 'none' : String(draft.defaultProfileId)}
					onValueChange={(value) =>
						(draft.defaultProfileId = value === 'none' ? null : Number(value))}
					disabled={!manage || current.overridden.includes('defaultProfileId')}
				>
					<Select.Trigger id="subtitles-default-profile" class="w-full">
						{profiles.data?.find((profile) => profile.id === draft.defaultProfileId)?.name ??
							(draft.defaultProfileId === null ? 'No subtitles wanted' : 'Choose a profile')}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="none" label="No subtitles wanted" />
						{#each profiles.data ?? [] as profile (profile.id)}
							<Select.Item value={String(profile.id)} label={profile.name} />
						{/each}
					</Select.Content>
				</Select.Root>
				<FieldError message={fieldErrors.defaultProfileId} />
				{#if current.overridden.includes('defaultProfileId')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
				{#if profiles.isError}
					<p class="text-xs text-destructive">{profiles.error.message}</p>
				{/if}
			</div>
			<div class="grid gap-2">
				<Label for="subtitles-minimum-score">Minimum score</Label>
				<Input
					id="subtitles-minimum-score"
					type="number"
					step="1"
					min="0"
					max="100"
					class="w-32 tabular-nums"
					disabled={!manage || current.overridden.includes('minimumScore')}
					value={draft.minimumScore}
					oninput={(event) => (draft.minimumScore = parseScore(event.currentTarget.value))}
				/>
				<FieldError message={fieldErrors.minimumScore} />
				<p class="text-xs text-muted-foreground">From 0 to 100.</p>
				{#if current.overridden.includes('minimumScore')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>
			<div class="flex items-center gap-2">
				<Switch
					id="subtitles-exclude-machine"
					disabled={!manage || current.overridden.includes('excludeMachineTranslated')}
					bind:checked={draft.excludeMachineTranslated}
				/>
				<Label for="subtitles-exclude-machine">Do not download machine translated subtitles</Label>
				<FieldError message={fieldErrors.excludeMachineTranslated} />
				{#if current.overridden.includes('excludeMachineTranslated')}
					<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
				{/if}
			</div>

			<fieldset class="grid gap-4 rounded-md border p-3">
				<legend class="px-1 text-sm font-medium">OpenSubtitles</legend>
				<div class="grid gap-2">
					<Label for="subtitles-api-key">API key</Label>
					<Input
						id="subtitles-api-key"
						type="password"
						autocomplete="new-password"
						class="font-mono"
						disabled={!manage || current.overridden.includes('apiKey')}
						bind:value={draft.apiKey}
					/>
					<FieldError message={fieldErrors.apiKey} />
					{#if current.overridden.includes('apiKey')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
					{#if current.apiKeyMustBeReentered}
						<p class="text-xs text-destructive">
							The stored API key cannot be read. Enter it again.
						</p>
					{:else if storedApiKey}
						<p class="text-xs text-muted-foreground">
							A key is stored. Enter a new one to replace it, or leave the field empty to keep it.
						</p>
					{/if}
				</div>
				<div class="grid gap-2">
					<Label for="subtitles-username">Username</Label>
					<Input
						id="subtitles-username"
						type="text"
						autocomplete="username"
						disabled={!manage || current.overridden.includes('username')}
						bind:value={draft.username}
					/>
					<FieldError message={fieldErrors.username} />
					{#if current.overridden.includes('username')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
				</div>
				<div class="grid gap-2">
					<Label for="subtitles-password">Password</Label>
					<Input
						id="subtitles-password"
						type="password"
						autocomplete="new-password"
						disabled={!manage || current.overridden.includes('password')}
						bind:value={draft.password}
					/>
					<FieldError message={fieldErrors.password} />
					{#if current.overridden.includes('password')}
						<Badge variant="secondary" class="w-fit">Set by an environment variable</Badge>
					{/if}
					{#if storedCredentials}
						<p class="text-xs text-muted-foreground">
							A username and password are stored. Enter new ones to replace them, or leave the
							fields empty to keep them.
						</p>
					{/if}
				</div>
				{#if storedApiKey || storedCredentials}
					<div class="flex flex-wrap gap-2">
						{#if storedApiKey}<Badge variant="secondary">API key stored</Badge>{/if}
						{#if storedCredentials}<Badge variant="secondary">Credentials stored</Badge>{/if}
					</div>
				{/if}
			</fieldset>

			{#if failure || problem}
				<p role="alert" class="text-sm text-destructive">{failure || problem}</p>
			{/if}
			{#if saved}
				<p role="status" class="text-sm text-muted-foreground">{saved}</p>
			{/if}
			{#if manage}
				<div class="flex flex-wrap gap-2">
					<Button type="submit" disabled={!dirty || problem !== '' || save.isPending}>
						{save.isPending ? 'Saving…' : 'Save'}
					</Button>
					{#if current.hasApiKey && !current.overridden.includes('apiKey')}
						<Button
							type="button"
							variant="outline"
							disabled={save.isPending}
							onclick={() => save.mutate({ apiKey: '' })}
						>
							Remove the API key
						</Button>
					{/if}
					{#if !current.overridden.includes('username') || !current.overridden.includes('password')}
						<Button
							type="button"
							variant="outline"
							disabled={save.isPending}
							onclick={() => save.mutate(credentialsRemovalPatch(current))}
						>
							Remove stored credentials
						</Button>
					{/if}
				</div>
			{/if}
		</form>
	{/if}
{/if}
