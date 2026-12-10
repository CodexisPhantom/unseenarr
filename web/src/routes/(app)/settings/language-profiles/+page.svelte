<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import LanguageProfileFormDialog from '#lib/components/language-profile-form-dialog.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { session } from '#lib/session.svelte.js';
	import {
		cutoffLabel,
		itemsSummary,
		problemMessage,
		type LanguageProfile
	} from '#lib/subtitles.js';

	const read = $derived(session.can('library:read'));
	const manage = $derived(session.can('subtitles:manage'));

	const profiles = createQuery(() => ({
		queryKey: ['language-profiles'],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/language-profiles');
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		}
	}));

	let formOpen = $state(false);
	let editing = $state<LanguageProfile | null>(null);
	let deleting = $state<LanguageProfile | null>(null);
	let failure = $state('');

	const queryClient = useQueryClient();
	const remove = createMutation(() => ({
		mutationFn: async (profile: LanguageProfile) => {
			const { error } = await api.DELETE('/api/v1/language-profiles/{id}', {
				params: { path: { id: profile.id } }
			});
			if (error) throw new Error(problemMessage(error));
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = error.message),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['language-profiles'] })
	}));
</script>

<svelte:head>
	<title>Language profiles · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<div class="flex items-center justify-between">
		<h1 class="text-2xl font-semibold">Language profiles</h1>
		{#if manage}
			<Button
				onclick={() => {
					editing = null;
					formOpen = true;
				}}
			>
				New profile
			</Button>
		{/if}
	</div>
	<p class="mt-1 text-sm text-muted-foreground">
		A profile lists the subtitles a movie wants, in order of preference, and where the search stops.
	</p>

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if profiles.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if profiles.isError}
		<p class="mt-4 text-destructive">{profiles.error.message}</p>
	{:else if profiles.data.length === 0}
		<p class="mt-4 text-muted-foreground">There are no language profiles.</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>Name</Table.Head>
					<Table.Head>Wanted subtitles</Table.Head>
					<Table.Head>Cutoff</Table.Head>
					{#if manage}<Table.Head class="text-end">Actions</Table.Head>{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each profiles.data as profile (profile.id)}
					<Table.Row>
						<Table.Cell class="font-medium">{profile.name}</Table.Cell>
						<Table.Cell class="max-w-md truncate" title={itemsSummary(profile.items)}>
							{itemsSummary(profile.items)}
						</Table.Cell>
						<Table.Cell>{cutoffLabel(profile)}</Table.Cell>
						{#if manage}
							<Table.Cell class="space-x-2 text-end">
								<Button
									variant="outline"
									size="sm"
									onclick={() => {
										editing = profile;
										formOpen = true;
									}}
								>
									Edit
								</Button>
								<Button variant="outline" size="sm" onclick={() => (deleting = profile)}>
									Delete
								</Button>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	{#if manage}
		<LanguageProfileFormDialog bind:open={formOpen} profile={editing} />

		<AlertDialog.Root open={deleting !== null} onOpenChange={(open) => !open && (deleting = null)}>
			<AlertDialog.Content>
				<AlertDialog.Header>
					<AlertDialog.Title>Delete {deleting?.name}?</AlertDialog.Title>
					<AlertDialog.Description>
						A profile that a movie uses cannot be deleted. This cannot be undone.
					</AlertDialog.Description>
				</AlertDialog.Header>
				<AlertDialog.Footer>
					<AlertDialog.Cancel>Cancel</AlertDialog.Cancel>
					<AlertDialog.Action
						onclick={() => {
							if (deleting) remove.mutate(deleting);
							deleting = null;
						}}
					>
						Delete
					</AlertDialog.Action>
				</AlertDialog.Footer>
			</AlertDialog.Content>
		</AlertDialog.Root>
	{/if}
{/if}
