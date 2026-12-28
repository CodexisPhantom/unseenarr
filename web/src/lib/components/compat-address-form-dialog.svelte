<script lang="ts">
	import { tick } from 'svelte';
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import {
		availableProfiles,
		moveProfile,
		urlBase,
		type CompatAddress,
		type QualityProfile
	} from '#lib/compat-addresses.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		address,
		addresses,
		profiles
	}: {
		open: boolean;
		address: CompatAddress | null;
		addresses: readonly CompatAddress[];
		profiles: readonly QualityProfile[];
	} = $props();

	type Draft = { mediaKind: string; slug: string; profileIds: number[] };

	let draft = $state<Draft>({ mediaKind: 'movie', slug: '', profileIds: [] });
	let addProfileId = $state('');
	let attempted = $state(false);
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const queryClient = useQueryClient();

	$effect(() => {
		if (!open) return;
		draft = address
			? {
					mediaKind: address.mediaKind,
					slug: address.slug,
					profileIds: address.profiles.map((profile) => profile.id)
				}
			: { mediaKind: 'movie', slug: '', profileIds: [] };
		addProfileId = '';
		attempted = false;
		failure = '';
		fieldErrors = {};
	});

	const candidates = $derived(
		availableProfiles(profiles, addresses, address, draft.mediaKind, draft.profileIds)
	);
	const selectedNames = $derived(
		draft.profileIds.map((id) => profileName(id))
	);
	const clientErrors = $derived({
		mediaKind:
			draft.mediaKind === 'movie' || draft.mediaKind === 'show'
				? ''
				: 'Choose movies or TV shows.',
		slug:
			draft.slug.trim() === ''
				? 'Enter a URL slug.'
				: /^[a-z0-9-]{1,64}$/.test(draft.slug.trim().toLowerCase())
					? ''
					: 'Use 1 to 64 lower-case letters, digits or hyphens.',
		profileIds: draft.profileIds.length === 0 ? 'Choose at least one profile.' : ''
	});
	const localProblem = $derived(Object.values(clientErrors).some(Boolean));
	const errors = $derived(
		attempted
			? {
					...fieldErrors,
					mediaKind: fieldErrors.mediaKind || clientErrors.mediaKind,
					slug: fieldErrors.slug || clientErrors.slug,
					profileIds: fieldErrors.profileIds || clientErrors.profileIds
				}
			: fieldErrors
	);

	function profileName(id: number): string {
		return (
			profiles.find((profile) => profile.id === id)?.name ??
			address?.profiles.find((profile) => profile.id === id)?.name ??
			`Profile #${id}`
		);
	}

	async function move(index: number, delta: -1 | 1) {
		const id = draft.profileIds[index];
		if (id === undefined) return;
		const target = index + delta;
		draft.profileIds = moveProfile(draft.profileIds, index, target);
		let direction = delta < 0 ? 'up' : 'down';
		if (target === 0 && direction === 'up') direction = 'down';
		else if (target === draft.profileIds.length - 1 && direction === 'down') direction = 'up';
		await tick();
		document.getElementById(`${direction}-${id}`)?.focus();
	}

	const save = createMutation(() => ({
		mutationFn: async () => {
			const body = {
				mediaKind: draft.mediaKind,
				slug: draft.slug.trim(),
				profileIds: draft.profileIds
			};
			const { error } = address
				? await api.PUT('/api/v1/compat-addresses/{id}', {
						params: { path: { id: address.id } },
						body
					})
				: await api.POST('/api/v1/compat-addresses', { body });
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['compat-addresses'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, {
				fields: ['mediaKind', 'slug', 'profileIds']
			});
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>
				{address ? `Edit ${urlBase(address.mediaKind, address.slug)}` : 'New server address'}
			</Dialog.Title>
			<Dialog.Description>
				An address gives Seerr its own Radarr or Sonarr server entry with only the quality
				profiles chosen here.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="flex flex-col gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				attempted = true;
				if (localProblem || save.isPending) return;
				save.mutate();
			}}
		>
			<Field.FieldGroup class="gap-4">
				<Field.Field data-invalid={Boolean(errors.mediaKind)}>
					<Field.FieldLabel for="compat-address-kind">Kind</Field.FieldLabel>
					{#if address}
						<p id="compat-address-kind" class="text-sm">
							{address.mediaKind === 'show' ? 'TV shows (Sonarr)' : 'Movies (Radarr)'}
						</p>
					{:else}
						<Select.Root
							type="single"
							value={draft.mediaKind}
							onValueChange={(value) => {
								if (!value || value === draft.mediaKind) return;
								draft.mediaKind = value;
								draft.profileIds = [];
								addProfileId = '';
							}}
						>
							<Select.Trigger id="compat-address-kind" class="w-full">
								{draft.mediaKind === 'show' ? 'TV shows (Sonarr)' : 'Movies (Radarr)'}
							</Select.Trigger>
							<Select.Content>
								<Select.Item value="movie" label="Movies (Radarr)" />
								<Select.Item value="show" label="TV shows (Sonarr)" />
							</Select.Content>
						</Select.Root>
					{/if}
					<FieldError message={errors.mediaKind} />
				</Field.Field>
				<Field.Field data-invalid={Boolean(errors.slug)}>
					<Field.FieldLabel for="compat-address-slug">URL slug</Field.FieldLabel>
					<Input
						id="compat-address-slug"
						placeholder="4k"
						autocomplete="off"
						bind:value={draft.slug}
						aria-invalid={Boolean(errors.slug)}
					/>
					<FieldError message={errors.slug} />
					<Field.FieldDescription>
						The path after /radarr/ or /sonarr/. Lower case letters, digits and hyphens.
					</Field.FieldDescription>
				</Field.Field>
				<Field.Field data-invalid={Boolean(errors.profileIds)}>
					<Field.FieldLabel for="compat-address-add-profile">
						Quality profiles, in shown order
					</Field.FieldLabel>
					<p class="text-sm text-muted-foreground">
						A profile belongs to only one address. Seerr offers these profiles in the order
						below.
					</p>
					{#if draft.profileIds.length === 0}
						<p class="text-sm text-muted-foreground">No profiles chosen yet.</p>
					{:else}
						<div class="flex flex-col gap-2">
							{#each draft.profileIds as id, index (id)}
								<div class="flex flex-wrap items-center gap-2">
									<span class="min-w-32 flex-1 text-sm font-medium">
										{selectedNames[index]}
									</span>
									<Button
										id={`up-${id}`}
										type="button"
										variant="outline"
										size="sm"
										disabled={index === 0}
										aria-label={`Move ${selectedNames[index]} up`}
										onclick={() => move(index, -1)}
									>
										Up
									</Button>
									<Button
										id={`down-${id}`}
										type="button"
										variant="outline"
										size="sm"
										disabled={index === draft.profileIds.length - 1}
										aria-label={`Move ${selectedNames[index]} down`}
										onclick={() => move(index, 1)}
									>
										Down
									</Button>
									<Button
										type="button"
										variant="outline"
										size="sm"
										aria-label={`Remove ${selectedNames[index]}`}
										onclick={() => {
											draft.profileIds = draft.profileIds.filter(
												(selected) => selected !== id
											);
										}}
									>
										Remove
									</Button>
								</div>
							{/each}
						</div>
					{/if}
					<div class="flex items-center gap-2">
						<Select.Root
							type="single"
							value={addProfileId === '' ? undefined : addProfileId}
							onValueChange={(value) => {
								if (!value) return;
								draft.profileIds = [...draft.profileIds, Number(value)];
								addProfileId = '';
							}}
							disabled={candidates.length === 0}
						>
							<Select.Trigger
								id="compat-address-add-profile"
								aria-label="Add profile"
								class="w-full"
							>
								{addProfileId === ''
									? candidates.length === 0
										? 'No more profiles available'
										: 'Choose a profile to add'
									: profileName(Number(addProfileId))}
							</Select.Trigger>
							<Select.Content>
								{#each candidates as profile (profile.id)}
									<Select.Item value={String(profile.id)} label={profile.name} />
								{/each}
							</Select.Content>
						</Select.Root>
					</div>
					<FieldError message={errors.profileIds} />
					<Field.FieldDescription>
						When a title has several of these profiles, the first one with a file is shown.
					</Field.FieldDescription>
				</Field.Field>
			</Field.FieldGroup>
			{#if failure}
				<p role="alert" class="text-sm text-destructive">{failure}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending}>
					{save.isPending ? 'Saving…' : 'Save'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
