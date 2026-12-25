<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Textarea } from '#lib/components/ui/textarea/index.js';
	import { problemError } from '#lib/problem-errors.js';
	import {
		newRequestPayload,
		requestCreateFailure,
		requestKindLabel,
		requestLookupYear,
		type MediaRequest,
		type RequestLookupItem,
		type RequestOptions
	} from '#lib/requests.js';
	import { qualityProfilesForKind, rootFoldersForKind } from '#lib/root-folders.js';

	let {
		open = $bindable(false),
		result,
		options,
		existing = [],
		oncreated
	}: {
		open: boolean;
		result: RequestLookupItem;
		options: RequestOptions;
		existing?: readonly MediaRequest[];
		oncreated: (request: MediaRequest) => void;
	} = $props();

	let rootFolderId = $state<number | null>(null);
	let profileId = $state<number | null>(null);
	let message = $state('');
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const rootFolders = $derived(rootFoldersForKind(options.rootFolders, result.targetKind));
	const profiles = $derived(qualityProfilesForKind(options.qualityProfiles, result.targetKind));
	const year = $derived(requestLookupYear(result));

	// Start from the first offered folder each time the dialog opens.
	$effect(() => {
		if (!open) return;
		rootFolderId = rootFolders[0]?.id ?? null;
		profileId = null;
		message = '';
		failure = '';
		fieldErrors = {};
	});

	const queryClient = useQueryClient();
	const create = createMutation(() => ({
		mutationFn: async () => {
			if (rootFolderId === null) throw new Error('Choose a root folder.');
			const { data, error } = await api.POST('/api/v1/requests', {
				body: newRequestPayload(result, rootFolderId, profileId, message)
			});
			if (!data) throw problemError(error, 'The request could not be created.');
			return data;
		},
		onSuccess: async (request) => {
			await queryClient.invalidateQueries({ queryKey: ['my-requests'] });
			open = false;
			oncreated(request);
		},
		onError: (error) => {
			const selected = rootFolders.find((folder) => folder.id === rootFolderId);
			const applied = requestCreateFailure(error, existing, {
				targetKind: result.targetKind,
				tmdbId: result.tmdbId,
				tvdbId: result.tvdbId,
				libraryId: selected?.libraryId ?? null
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-md">
		<Dialog.Header>
			<Dialog.Title>Request {result.title}{year ? ` (${year})` : ''}</Dialog.Title>
			<Dialog.Description>
				{requestKindLabel(result.targetKind)}. Choose where it goes and what the approver should
				know.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				create.mutate();
			}}
		>
			<div class="grid gap-2">
				<Label for="request-root-folder">Root folder</Label>
				{#if rootFolders.length === 0}
					<p role="alert" class="text-sm text-destructive">
						No root folder for {requestKindLabel(result.targetKind).toLowerCase()} is available
						in your libraries. Ask an administrator to add one.
					</p>
				{:else}
					<Select.Root
						type="single"
						value={rootFolderId === null ? '' : String(rootFolderId)}
						onValueChange={(value) => (rootFolderId = Number(value))}
					>
						<Select.Trigger id="request-root-folder" class="w-full">
							{rootFolders.find((folder) => folder.id === rootFolderId)?.path ?? 'Choose a folder'}
						</Select.Trigger>
						<Select.Content>
							{#each rootFolders as folder (folder.id)}
								<Select.Item
									value={String(folder.id)}
									label={folder.accessible ? folder.path : `${folder.path} (not accessible)`}
								/>
							{/each}
						</Select.Content>
					</Select.Root>
				{/if}
				<FieldError message={fieldErrors.rootFolderId} />
			</div>
			{#if profiles.length > 0}
				<div class="grid gap-2">
					<Label for="request-quality-profile">Quality profile</Label>
					<Select.Root
						type="single"
						value={profileId === null ? 'default' : String(profileId)}
						onValueChange={(value) => (profileId = value === 'default' ? null : Number(value))}
					>
						<Select.Trigger id="request-quality-profile" class="w-full">
							{profileId === null
								? 'Default profile'
								: (profiles.find((profile) => profile.id === profileId)?.name ?? 'Default profile')}
						</Select.Trigger>
						<Select.Content>
							<Select.Item value="default" label="Default profile" />
							{#each profiles as profile (profile.id)}
								<Select.Item value={String(profile.id)} label={profile.name} />
							{/each}
						</Select.Content>
					</Select.Root>
					<p class="text-xs text-muted-foreground">
						Without a choice, approval adds the title with the default profile.
					</p>
					<FieldError message={fieldErrors.qualityProfileId} />
				</div>
			{/if}
			<div class="grid gap-2">
				<Label for="request-message">Message</Label>
				<Textarea
					id="request-message"
					rows={3}
					placeholder="Optional note for the approver"
					bind:value={message}
				/>
				<FieldError message={fieldErrors.message} />
			</div>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button
					type="submit"
					disabled={create.isPending || rootFolderId === null || rootFolders.length === 0}
				>
					{create.isPending ? 'Sending…' : 'Send request'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
