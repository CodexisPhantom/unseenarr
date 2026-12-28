<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import CompatAddressFormDialog from '#lib/components/compat-address-form-dialog.svelte';
	import NoAccess from '#lib/components/no-access.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import {
		copyForSeerr,
		mediaKindLabel,
		urlBase,
		type CompatAddress
	} from '#lib/compat-addresses.js';
	import { applyError, problemError } from '#lib/problem-errors.js';
	import { session } from '#lib/session.svelte.js';

	const manage = $derived(session.can('settings:manage'));
	const canReadProfiles = $derived(session.can('profiles:read'));

	const addresses = createQuery(() => ({
		queryKey: ['compat-addresses'],
		enabled: manage,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/compat-addresses');
			if (!data) throw new Error(error?.detail ?? 'The server addresses could not be loaded.');
			return data;
		}
	}));

	const profiles = createQuery(() => ({
		queryKey: ['quality-profiles'],
		enabled: manage && canReadProfiles,
		retry: false,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/quality-profiles');
			if (!data) throw new Error(error?.detail ?? 'The quality profiles could not be loaded.');
			return data;
		}
	}));
	const canEdit = $derived(canReadProfiles && !profiles.isError);

	let formOpen = $state(false);
	let editing = $state.raw<CompatAddress | null>(null);
	let deleting = $state<CompatAddress | null>(null);
	let failure = $state('');
	let copiedId = $state<number | null>(null);


	const queryClient = useQueryClient();
	const remove = createMutation(() => ({
		mutationFn: async (address: CompatAddress) => {
			const { error } = await api.DELETE('/api/v1/compat-addresses/{id}', {
				params: { path: { id: address.id } }
			});
			if (error) throw problemError(error);
		},
		onSuccess: () => (failure = ''),
		onError: (error) => (failure = applyError(error).formError),
		onSettled: () => queryClient.invalidateQueries({ queryKey: ['compat-addresses'] })
	}));

	async function copy(address: CompatAddress) {
		try {
			await navigator.clipboard.writeText(copyForSeerr(address));
			copiedId = address.id;
			failure = '';
			setTimeout(() => {
				if (copiedId === address.id) copiedId = null;
			}, 2000);
		} catch {
			failure = 'The values could not be copied to the clipboard.';
		}
	}
</script>

<svelte:head>
	<title>Server addresses · Unseenarr</title>
</svelte:head>

{#if !manage}
	<NoAccess anyOf={['settings:manage']} />
{:else}
	<div class="flex items-center justify-between">
		<h1 class="text-2xl font-semibold">Server addresses</h1>
		<Button
			disabled={!canEdit}
			onclick={() => {
				editing = null;
				formOpen = true;
			}}
		>
			New address
		</Button>
	</div>
	<p class="mt-1 max-w-3xl text-sm text-muted-foreground">
		Give Seerr its own Radarr and Sonarr server entries, each with its own quality profiles and
		status. Add an address in Seerr with the URL base and quality profiles shown here. A profile
		belongs to only one address. Removing an address or a profile from it changes no title and no
		file.
	</p>
	{#if !canReadProfiles}
		<p class="mt-1 text-sm text-muted-foreground">
			Creating or editing an address needs <code>profiles:read</code> to choose its quality
			profiles.
		</p>
	{/if}

	{#if failure}
		<p role="alert" class="mt-4 text-sm text-destructive">{failure}</p>
	{/if}

	{#if addresses.isPending}
		<p class="mt-4 text-muted-foreground">Loading…</p>
	{:else if addresses.isError}
		<p class="mt-4 text-destructive">{addresses.error.message}</p>
	{:else if addresses.data.length === 0}
		<p class="mt-4 text-muted-foreground">
			There are no server addresses. Create one for each Radarr or Sonarr profile group Seerr
			should offer.
		</p>
	{:else}
		<Table.Root class="mt-4">
			<Table.Header>
				<Table.Row>
					<Table.Head>URL base</Table.Head>
					<Table.Head>Kind</Table.Head>
					<Table.Head>Quality profiles</Table.Head>
					<Table.Head>For Seerr</Table.Head>
					<Table.Head class="text-end">Actions</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each addresses.data as address (address.id)}
					{@const base = urlBase(address.mediaKind, address.slug)}
					<Table.Row>
						<Table.Cell class="font-mono text-xs">{base}</Table.Cell>
						<Table.Cell>
							<Badge variant="secondary">{mediaKindLabel(address.mediaKind)}</Badge>
						</Table.Cell>
						<Table.Cell>
							{address.profiles.map((profile) => profile.name).join(', ')}
						</Table.Cell>
						<Table.Cell>
							<Button
								variant="outline"
								size="sm"
								aria-label={`Copy values for ${base}`}
								onclick={() => copy(address)}
							>
								{copiedId === address.id ? 'Copied' : 'Copy for Seerr'}
							</Button>
						</Table.Cell>
						<Table.Cell class="text-end">
							<div class="flex justify-end gap-2">
								<Button
									variant="outline"
									size="sm"
									disabled={!canEdit}
									onclick={() => {
										editing = address;
										formOpen = true;
									}}
								>
									Edit
								</Button>
								<Button variant="outline" size="sm" onclick={() => (deleting = address)}>
									Delete
								</Button>
							</div>
						</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	{#if profiles.isError}
		<p class="mt-4 text-sm text-destructive">
			{profiles.error.message} Choosing quality profiles needs <code>profiles:read</code>.
		</p>
	{/if}

	{#if profiles.data}
		<CompatAddressFormDialog
			bind:open={formOpen}
			address={editing}
			addresses={addresses.data ?? []}
			profiles={profiles.data}
		/>
	{/if}

	<AlertDialog.Root open={deleting !== null} onOpenChange={(open) => !open && (deleting = null)}>
		<AlertDialog.Content>
			<AlertDialog.Header>
				<AlertDialog.Title>
					Delete {deleting ? urlBase(deleting.mediaKind, deleting.slug) : ''}?
				</AlertDialog.Title>
				<AlertDialog.Description>
					Seerr cannot use this address afterwards. Titles and files are not changed.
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
