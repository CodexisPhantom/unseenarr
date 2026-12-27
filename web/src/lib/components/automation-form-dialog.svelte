<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import {
		autoApproveOptions,
		CRON_PRESETS,
		DEFAULT_PROVIDER,
		filtersProblem,
		groupToolsByRisk,
		PROMPT_PLACEHOLDERS,
		RULE_EVENT_KINDS,
		ruleCreateBody,
		ruleDraftOf,
		ruleDraftProblem,
		ruleUpdateBody,
		type AiRule,
		type RuleDraft
	} from '#lib/automations.js';
	import FieldError from '#lib/components/field-error.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as Field from '#lib/components/ui/field/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { Textarea } from '#lib/components/ui/textarea/index.js';
	import { applyError, problemError } from '#lib/problem-errors.js';

	let {
		open = $bindable(false),
		rule,
		readOnly = false
	}: { open: boolean; rule: AiRule | null; readOnly?: boolean } = $props();

	const RULE_FIELDS = [
		'name',
		'enabled',
		'eventKind',
		'schedule',
		'filters',
		'promptTemplate',
		'providerId',
		'tools',
		'autoApprove',
		'debounceSeconds',
		'cooldownSeconds',
		'maxRunsPerHour',
		'maxTokensPerDay'
	];

	let draft = $state<RuleDraft>(ruleDraftOf(null));
	let failure = $state('');
	let fieldErrors = $state<Record<string, string>>({});
	let showProblems = $state(false);

	const queryClient = useQueryClient();

	const providers = createQuery(() => ({
		queryKey: ['ai-providers'],
		enabled: open,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/ai/providers');
			if (!data) throw new Error(error?.detail ?? 'The AI providers could not be loaded.');
			return data;
		}
	}));

	const tools = createQuery(() => ({
		queryKey: ['ai-tools'],
		enabled: open,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/ai/tools');
			if (!data) throw new Error(error?.detail ?? 'The AI tools could not be loaded.');
			return data;
		}
	}));

	$effect(() => {
		if (!open) return;
		draft = ruleDraftOf(rule);
		failure = '';
		fieldErrors = {};
		showProblems = false;
	});

	const problem = $derived(ruleDraftProblem(draft));
	const providerOptions = $derived(providers.data ?? []);
	const toolOptions = $derived(tools.data ?? []);
	const toolGroups = $derived(groupToolsByRisk(toolOptions));
	const autoOptions = $derived(autoApproveOptions(toolOptions, draft.tools));
	const hiddenTools = $derived(
		readOnly && tools.data !== undefined
			? draft.tools.filter((name) => !toolOptions.some((tool) => tool.name === name))
			: []
	);
	const hiddenAutoApprove = $derived(
		readOnly && tools.data !== undefined
			? draft.autoApprove.filter((name) => !autoOptions.some((tool) => tool.name === name))
			: []
	);
	const providerLabel = $derived(
		providerOptions.find((provider) => String(provider.id) === draft.providerId)?.name ??
			(draft.providerId === DEFAULT_PROVIDER
				? 'Default (first enabled)'
				: `Provider #${draft.providerId}`)
	);
	const filtersMessage = $derived(
		fieldErrors.filters ?? (draft.trigger === 'event' ? filtersProblem(draft) : '')
	);

	function toggleTool(name: string, checked: boolean) {
		showProblems = true;
		if (checked) {
			if (!draft.tools.includes(name)) draft.tools = [...draft.tools, name];
		} else {
			draft.tools = draft.tools.filter((tool) => tool !== name);
			draft.autoApprove = draft.autoApprove.filter((tool) => tool !== name);
		}
	}

	function toggleAutoApprove(name: string, checked: boolean) {
		showProblems = true;
		draft.autoApprove = checked
			? [...draft.autoApprove.filter((tool) => tool !== name), name]
			: draft.autoApprove.filter((tool) => tool !== name);
	}

	const save = createMutation(() => ({
		mutationFn: async () => {
			if (readOnly) return;
			const body = rule
				? ruleUpdateBody(draft, toolOptions)
				: ruleCreateBody(draft, toolOptions);
			const { error } = rule
				? await api.PATCH('/api/v1/ai/rules/{id}', {
						params: { path: { id: rule.id } },
						body
					})
				: await api.POST('/api/v1/ai/rules', { body });
			if (error) throw problemError(error);
		},
		onSuccess: async () => {
			await queryClient.invalidateQueries({ queryKey: ['ai-rules'] });
			open = false;
		},
		onError: (error) => {
			const applied = applyError(error, { fields: RULE_FIELDS });
			fieldErrors = applied.fields;
			failure = applied.formError;
		}
	}));
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-2xl">
		<Dialog.Header>
			<Dialog.Title>
				{readOnly ? `View ${rule?.name ?? 'automation'}` : rule ? `Edit ${rule.name}` : 'New automation'}
			</Dialog.Title>
			<Dialog.Description>
				{readOnly
					? 'Only the rule creator can change these settings.'
					: 'Rules run as their creator when a domain event matches or a cron schedule fires.'}
			</Dialog.Description>
		</Dialog.Header>
		<form
			class="grid gap-4"
			oninput={() => (showProblems = true)}
			onsubmit={(event) => {
				event.preventDefault();
				showProblems = true;
				if (!readOnly && !problem) save.mutate();
			}}
		>
			<Field.FieldGroup class="gap-4">
				<div class="grid gap-4 sm:grid-cols-2">
					<Field.Field data-invalid={Boolean(fieldErrors.name)}>
						<Field.FieldLabel for="automation-name">Name</Field.FieldLabel>
						<Input
							id="automation-name"
							required
							maxlength={120}
							disabled={readOnly}
							bind:value={draft.name}
						/>
						<FieldError message={fieldErrors.name} />
					</Field.Field>
					<Field.Field>
						<Field.FieldLabel for="automation-trigger">Trigger type</Field.FieldLabel>
						<Select.Root
							type="single"
							value={draft.trigger}
							onValueChange={(value) => {
								if (readOnly || (value !== 'event' && value !== 'schedule')) return;
								draft.trigger = value;
								if (value === 'schedule') draft.debounceSeconds = 0;
								showProblems = true;
							}}
						>
							<Select.Trigger id="automation-trigger" class="w-full" disabled={readOnly}>
								{draft.trigger === 'schedule' ? 'Schedule' : 'Event'}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									<Select.Item value="event" label="Event" />
									<Select.Item value="schedule" label="Schedule" />
								</Select.Group>
							</Select.Content>
						</Select.Root>
					</Field.Field>
				</div>

				{#if draft.trigger === 'schedule'}
					<Field.Field data-invalid={Boolean(fieldErrors.schedule)}>
						<Field.FieldLabel for="automation-schedule">Cron expression</Field.FieldLabel>
						<Input
							id="automation-schedule"
							class="font-mono"
							autocomplete="off"
							placeholder="0 3 * * *"
							disabled={readOnly}
							bind:value={draft.schedule}
						/>
						<FieldError message={fieldErrors.schedule} />
						<Field.Description>
							Five fields: minute, hour, day of month, month and day of week. Times are UTC.
						</Field.Description>
						<div class="flex flex-wrap gap-2">
							{#each CRON_PRESETS as preset (preset.expression)}
								<Button
									type="button"
									variant="outline"
									size="sm"
									disabled={readOnly}
									onclick={() => {
										draft.schedule = preset.expression;
										showProblems = true;
									}}
								>
									{preset.label}
								</Button>
							{/each}
						</div>
					</Field.Field>
				{:else}
					<Field.Field data-invalid={Boolean(fieldErrors.eventKind)}>
						<Field.FieldLabel for="automation-event-kind">Event kind</Field.FieldLabel>
						<Select.Root
							type="single"
							value={draft.eventKind}
							onValueChange={(value) => {
								if (!readOnly && value) {
									draft.eventKind = value;
									showProblems = true;
								}
							}}
						>
							<Select.Trigger id="automation-event-kind" class="w-full" disabled={readOnly}>
								{draft.eventKind}
							</Select.Trigger>
							<Select.Content>
								<Select.Group>
									{#each RULE_EVENT_KINDS as kind (kind)}
										<Select.Item value={kind} label={kind} />
									{/each}
								</Select.Group>
							</Select.Content>
						</Select.Root>
						<FieldError message={fieldErrors.eventKind} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(filtersMessage)}>
						<Field.FieldLabel for="automation-filters">Filters (JSON)</Field.FieldLabel>
						<Textarea
							id="automation-filters"
							class="min-h-24 font-mono text-xs"
							rows={4}
							disabled={readOnly}
							bind:value={draft.filters}
						/>
						<FieldError message={filtersMessage} />
						<Field.Description>
							An object of event field paths to a literal or an operator object such as
							{'{ "movieId": 7 }'}.
						</Field.Description>
					</Field.Field>
				{/if}

				<Field.Field data-invalid={Boolean(fieldErrors.promptTemplate)}>
					<Field.FieldLabel for="automation-prompt">Prompt template</Field.FieldLabel>
					<Textarea
						id="automation-prompt"
						class="min-h-28"
						rows={5}
						disabled={readOnly}
						bind:value={draft.promptTemplate}
					/>
					<FieldError message={fieldErrors.promptTemplate} />
					<Field.Description>
						Available placeholders: {PROMPT_PLACEHOLDERS.join(', ')}. Payload fields also resolve
						directly, for example {'{{title}}'}.
					</Field.Description>
				</Field.Field>

				<Field.Field data-invalid={Boolean(fieldErrors.providerId)}>
					<Field.FieldLabel for="automation-provider">Provider</Field.FieldLabel>
					<Select.Root
						type="single"
						value={draft.providerId}
						onValueChange={(value) => {
							if (!readOnly && value) {
								draft.providerId = value;
								showProblems = true;
							}
						}}
					>
						<Select.Trigger id="automation-provider" class="w-full" disabled={readOnly}>
							{providerLabel}
						</Select.Trigger>
						<Select.Content>
							<Select.Group>
								<Select.Item value={DEFAULT_PROVIDER} label="Default (first enabled)" />
								{#each providerOptions as provider (provider.id)}
									<Select.Item value={String(provider.id)} label={provider.name} />
								{/each}
							</Select.Group>
						</Select.Content>
					</Select.Root>
					<FieldError message={fieldErrors.providerId} />
					{#if providers.isError}
						<p role="alert" class="text-sm text-destructive">{providers.error.message}</p>
					{/if}
				</Field.Field>

				<Field.FieldSet>
					<Field.FieldLegend variant="label">Tools</Field.FieldLegend>
					<Field.Field data-invalid={Boolean(fieldErrors.tools)}>
						{#if tools.isPending}
							<p class="text-sm text-muted-foreground">Loading tools…</p>
						{:else if tools.isError}
							<p role="alert" class="text-sm text-destructive">{tools.error.message}</p>
						{:else if toolGroups.length === 0}
							<p class="text-sm text-muted-foreground">No tools are available to this account.</p>
						{:else}
							<div class="flex flex-col gap-4">
								{#each toolGroups as group (group.risk)}
									<div class="flex flex-col gap-2">
										<h3 class="text-sm font-medium">{group.label}</h3>
										{#each group.tools as tool (tool.name)}
											<label class="flex items-start gap-2 text-sm">
												<Checkbox
													aria-label={tool.name}
													checked={draft.tools.includes(tool.name)}
													disabled={readOnly}
													onCheckedChange={(checked) => toggleTool(tool.name, checked === true)}
												/>
												<span class="flex min-w-0 flex-col gap-1">
													<span class="flex flex-wrap items-center gap-2">
														<span class="font-mono text-xs">{tool.name}</span>
														{#if tool.requiresApproval}
															<Badge variant="outline">Needs approval</Badge>
														{/if}
														{#if tool.mayAutoApprove}
															<Badge variant="secondary">May auto-approve</Badge>
														{/if}
														{#if tool.permission}
															<Badge variant="ghost">{tool.permission}</Badge>
														{/if}
													</span>
													<span class="text-xs text-muted-foreground">{tool.description}</span>
												</span>
											</label>
										{/each}
									</div>
								{/each}
							</div>
						{/if}
						{#if hiddenTools.length > 0}
							<div class="flex flex-col gap-2">
								<p class="text-sm font-medium">Other configured tools</p>
								{#each hiddenTools as name (name)}
									<label class="flex items-start gap-2 text-sm">
										<Checkbox aria-label={name} checked disabled />
										<span class="font-mono text-xs">{name}</span>
									</label>
								{/each}
							</div>
						{/if}
						<FieldError message={fieldErrors.tools} />
					</Field.Field>
				</Field.FieldSet>

				<Field.FieldSet>
					<Field.FieldLegend variant="label">Auto-approve</Field.FieldLegend>
					<Field.Field data-invalid={Boolean(fieldErrors.autoApprove)}>
						{#if autoOptions.length === 0 && !readOnly}
							<p class="text-sm text-muted-foreground">
								Select a mutate tool above to let the rule run it without waiting for approval.
							</p>
						{:else if autoOptions.length > 0}
							<div class="flex flex-col gap-2">
								{#each autoOptions as tool (tool.name)}
									<label class="flex items-start gap-2 text-sm">
										<Checkbox
											aria-label={`Auto-approve ${tool.name}`}
											checked={draft.autoApprove.includes(tool.name)}
											disabled={readOnly}
											onCheckedChange={(checked) => toggleAutoApprove(tool.name, checked === true)}
										/>
										<span class="flex flex-col gap-1">
											<span class="font-mono text-xs">{tool.name}</span>
											<span class="text-xs text-muted-foreground">{tool.description}</span>
										</span>
									</label>
								{/each}
							</div>
						{/if}
						{#if hiddenAutoApprove.length > 0}
							<div class="flex flex-col gap-2">
								<p class="text-sm font-medium">Other configured auto-approvals</p>
								{#each hiddenAutoApprove as name (name)}
									<label class="flex items-start gap-2 text-sm">
										<Checkbox aria-label={`Auto-approve ${name}`} checked disabled />
										<span class="font-mono text-xs">{name}</span>
									</label>
								{/each}
							</div>
						{/if}
						<FieldError message={fieldErrors.autoApprove} />
						<Field.Description>
							Only selected mutate tools can be auto-approved. Destructive tools always wait for a
							person.
						</Field.Description>
					</Field.Field>
				</Field.FieldSet>

				<div class="grid gap-4 sm:grid-cols-2">
					{#if draft.trigger === 'event'}
						<Field.Field data-invalid={Boolean(fieldErrors.debounceSeconds)}>
							<Field.FieldLabel for="automation-debounce">Debounce (seconds)</Field.FieldLabel>
							<Input
								id="automation-debounce"
								type="number"
								min="0"
								max="86400"
								step="1"
								disabled={readOnly}
								bind:value={draft.debounceSeconds}
							/>
							<FieldError message={fieldErrors.debounceSeconds} />
						</Field.Field>
					{/if}
					<Field.Field data-invalid={Boolean(fieldErrors.cooldownSeconds)}>
						<Field.FieldLabel for="automation-cooldown">Cooldown (seconds)</Field.FieldLabel>
						<Input
							id="automation-cooldown"
							type="number"
							min="0"
							max="604800"
							step="1"
							disabled={readOnly}
							bind:value={draft.cooldownSeconds}
						/>
						<FieldError message={fieldErrors.cooldownSeconds} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.maxRunsPerHour)}>
						<Field.FieldLabel for="automation-runs-per-hour">Runs per hour</Field.FieldLabel>
						<Input
							id="automation-runs-per-hour"
							type="number"
							min="1"
							max="10000"
							step="1"
							disabled={readOnly}
							bind:value={draft.maxRunsPerHour}
						/>
						<FieldError message={fieldErrors.maxRunsPerHour} />
					</Field.Field>
					<Field.Field data-invalid={Boolean(fieldErrors.maxTokensPerDay)}>
						<Field.FieldLabel for="automation-tokens-per-day">Tokens per day</Field.FieldLabel>
						<Input
							id="automation-tokens-per-day"
							type="number"
							min="0"
							max="100000000"
							step="1"
							disabled={readOnly}
							bind:value={draft.maxTokensPerDay}
						/>
						<FieldError message={fieldErrors.maxTokensPerDay} />
						<Field.Description>Zero removes the rule token cap.</Field.Description>
					</Field.Field>
				</div>

				<div class="flex items-center justify-between gap-4">
					<Field.FieldLabel for="automation-enabled">Enabled</Field.FieldLabel>
					<Switch
						id="automation-enabled"
						disabled={readOnly}
						bind:checked={draft.enabled}
						onCheckedChange={() => (showProblems = true)}
					/>
				</div>
				<FieldError message={fieldErrors.enabled} />
			</Field.FieldGroup>

			{#if failure || (!readOnly && showProblems && problem)}
				<p role="alert" class="text-sm text-destructive">{failure || problem}</p>
			{/if}
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (open = false)}>
					{readOnly ? 'Close' : 'Cancel'}
				</Button>
				{#if !readOnly}
					<Button type="submit" disabled={save.isPending || problem !== ''}>Save</Button>
				{/if}
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>
