<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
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
		createRequestBody,
		draftOf,
		draftProblem,
		eventOptionsForKind,
		eventsForKind,
		isNotificationKind,
		kindLabel,
		NOTIFICATION_KINDS,
		requestBody,
		urlPlaceholder,
		type Draft,
		type NotificationEvent,
		type NotificationTarget
	} from '#lib/notifications.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		target
	}: { open: boolean; target: NotificationTarget | null } = $props();

	let draft = $state<Draft>(draftOf(null));
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});

	const queryClient = useQueryClient();

	// Start from the target being edited, or from a new one.
	$effect(() => {
		if (!open) return;
		draft = draftOf(target);
		failure = '';
		fieldErrors = {};
	});

	const problem = $derived(draftProblem(draft, target !== null));

	function toggle(event: NotificationEvent, on: boolean) {
		draft.events = on
			? [...draft.events.filter((value) => value !== event), event]
			: draft.events.filter((value) => value !== event);
	}

	const save = createMutation(() => ({
		mutationFn: async () => {
			const { error } = target
				? await api.PATCH('/api/v1/settings/notifications/{id}', {
						params: { path: { id: target.id } },
						body: requestBody(draft)
					})
				: await api.POST('/api/v1/settings/notifications', {
						// `draftProblem` guarantees a URL for a new target.
						body: createRequestBody(draft)
					});
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['notifications'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, { fields: ['name', 'kind', 'url', 'events'] });
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-xl">
		<Dialog.Header>
			<Dialog.Title>{target ? `Edit ${target.name}` : 'New notification target'}</Dialog.Title>
			<Dialog.Description>
				A webhook or a Discord channel that receives a message for each selected event.
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			onsubmit={(event) => {
				event.preventDefault();
				if (!problem) save.mutate();
			}}
		>
			<div class="grid gap-4 sm:grid-cols-2">
				<div class="grid gap-2">
					<Label for="notification-name">Name</Label>
					<Input id="notification-name" required maxlength={64} bind:value={draft.name} />
					<FieldError message={fieldErrors.name} />
				</div>
				<div class="grid gap-2">
					<Label for="notification-kind">Type</Label>
					{#if target}
						<Input id="notification-kind" value={kindLabel(target.kind)} disabled />
					{:else}
						<Select.Root
							type="single"
							value={draft.kind}
							onValueChange={(value) => {
								if (!isNotificationKind(value)) return;
								draft.kind = value;
								draft.events = eventsForKind(value, draft.events);
							}}
						>
							<Select.Trigger id="notification-kind" class="w-full">
								{kindLabel(draft.kind)}
							</Select.Trigger>
							<Select.Content>
								{#each NOTIFICATION_KINDS as option (option.value)}
									<Select.Item value={option.value} label={option.label} />
								{/each}
							</Select.Content>
						</Select.Root>
					{/if}
					<FieldError message={fieldErrors.kind} />
					{#if draft.kind === 'radarr_webhook' || draft.kind === 'sonarr_webhook'}
						<p class="text-xs text-muted-foreground sm:col-span-2">
							Arr-format targets only receive Grabbed and Imported events.
						</p>
					{/if}
				</div>
			</div>
			<div class="grid gap-2">
				<Label for="notification-url">URL</Label>
				<Input
					id="notification-url"
					type="url"
					autocomplete="off"
					required={!target}
					placeholder={target?.hasUrl ? 'Unchanged' : urlPlaceholder(draft.kind)}
					class="font-mono"
					bind:value={draft.url}
				/>
				<FieldError message={fieldErrors.url} />
				{#if target?.hasUrl}
					<p class="text-xs text-muted-foreground">
						The stored URL is unchanged. Type a new URL to replace it.
					</p>
				{/if}
			</div>
			{#if target?.urlMustBeReentered}
				<p class="text-sm text-destructive">The stored URL cannot be read. Enter it again.</p>
			{/if}
			<div class="grid gap-2">
				<span class="text-sm font-medium">Events</span>
				{#each eventOptionsForKind(draft.kind) as option (option.value)}
					<Label class="items-start gap-2 font-normal">
						<Checkbox
							checked={draft.events.includes(option.value)}
							onCheckedChange={(on) => toggle(option.value, on === true)}
						/>
						<span>
							{option.label}
							<span class="block text-xs text-muted-foreground">{option.hint}</span>
						</span>
					</Label>
				{/each}
				<FieldError message={fieldErrors.events} />
			</div>
			<div class="flex items-center justify-between gap-4">
				<Label for="notification-enabled">Enabled</Label>
				<Switch id="notification-enabled" bind:checked={draft.enabled} />
			</div>
			{#if failure || problem}
				<p role="alert" class="text-sm text-destructive">{failure || problem}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>Cancel</Button>
				<Button type="submit" disabled={save.isPending || problem !== ''}>Save</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
