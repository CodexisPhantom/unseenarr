<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import SubtitleSearchDialog from '#lib/components/subtitle-search-dialog.svelte';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { formatTimestamp } from '#lib/logs.js';
	import { session } from '#lib/session.svelte.js';
	import { languageProfilesQueryOptions, subtitlesQueryOptions } from '#lib/subtitle-queries.js';
	import {
		kindLabel,
		problemMessage,
		scanFinishedMessage,
		sortSubtitles,
		sourceLabel,
		subtitleFileId,
		type MediaKind,
		type Subtitle,
		type SubtitlesResponse
	} from '#lib/subtitles.js';

	let {
		kind,
		id,
		files
	}: {
		kind: MediaKind;
		id: number;
		files: readonly { id: number; relativePath: string }[];
	} = $props();

	const read = $derived(session.can('library:read'));
	const manage = $derived(session.can('subtitles:manage'));
	const fileKind = $derived(kind === 'movie' ? 'video' : 'episode');
	let failure = $state('');
	let status = $state('');
	let searchFile = $state<{ id: number; relativePath: string } | null>(null);
	let searchOpen = $state(false);
	let deleting = $state<Subtitle | null>(null);
	let deleteFailure = $state('');

	const subtitles = createQuery(() => ({
		...subtitlesQueryOptions(kind, id),
		enabled: read && Number.isInteger(id)
	}));
	const profiles = createQuery(() => ({
		...languageProfilesQueryOptions(),
		enabled: read
	}));

	const queryClient = useQueryClient();

	interface TitleTarget {
		kind: MediaKind;
		id: number;
	}

	interface SetProfileInput extends TitleTarget {
		languageProfileId: number | null;
	}

	interface RemoveInput extends TitleTarget {
		subtitle: Subtitle;
	}

	function isCurrent(target: TitleTarget): boolean {
		return target.kind === kind && target.id === id;
	}

	function profileName(profileId: number | null | undefined): string {
		if (profileId == null) return 'No subtitles wanted';
		return profiles.data?.find((profile) => profile.id === profileId)?.name ?? `Profile ${profileId}`;
	}

	const scan = createMutation(() => ({
		mutationFn: async (target: TitleTarget): Promise<SubtitlesResponse> => {
			if (target.kind === 'movie') {
				const { data, error } = await api.POST('/api/v1/movies/{id}/subtitles/scan', {
					params: { path: { id: target.id } }
				});
				if (!data) throw new Error(problemMessage(error ?? {}));
				return data;
			}
			const { data, error } = await api.POST('/api/v1/shows/{id}/subtitles/scan', {
				params: { path: { id: target.id } }
			});
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		},
		onSuccess: (data, target) => {
			queryClient.setQueryData<SubtitlesResponse>([target.kind, target.id, 'subtitles'], data);
			if (!isCurrent(target)) return;
			failure = '';
			status = scanFinishedMessage(data.subtitles.length);
		},
		onError: (error, target) => {
			if (!isCurrent(target)) return;
			failure = error.message;
			status = '';
		}
	}));

	const setProfile = createMutation(() => ({
		mutationFn: async ({
			kind: targetKind,
			id: targetId,
			languageProfileId
		}: SetProfileInput): Promise<SubtitlesResponse> => {
			if (targetKind === 'movie') {
				const { data, error } = await api.PUT('/api/v1/movies/{id}/language-profile', {
					params: { path: { id: targetId } },
					body: { languageProfileId }
				});
				if (!data) throw new Error(problemMessage(error ?? {}));
				return data;
			}
			const { data, error } = await api.PUT('/api/v1/shows/{id}/language-profile', {
				params: { path: { id: targetId } },
				body: { languageProfileId }
			});
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		},
		onSuccess: (data, target) => {
			queryClient.setQueryData<SubtitlesResponse>([target.kind, target.id, 'subtitles'], data);
			if (!isCurrent(target)) return;
			failure = '';
			status = '';
		},
		onError: (error, target) => {
			if (!isCurrent(target)) return;
			failure = error.message;
		}
	}));

	const remove = createMutation(() => ({
		mutationFn: async ({ kind: targetKind, id: targetId, subtitle }: RemoveInput) => {
			if (targetKind === 'movie') {
				const { error } = await api.DELETE('/api/v1/movies/{id}/subtitles/{sid}', {
					params: { path: { id: targetId, sid: subtitle.id } }
				});
				if (error) throw new Error(problemMessage(error ?? {}));
				return subtitle;
			}
			const { error } = await api.DELETE('/api/v1/shows/{id}/subtitles/{sid}', {
				params: { path: { id: targetId, sid: subtitle.id } }
			});
			if (error) throw new Error(problemMessage(error ?? {}));
			return subtitle;
		},
		onSuccess: (subtitle, target) => {
			queryClient.setQueryData<SubtitlesResponse>([target.kind, target.id, 'subtitles'], (current) =>
				current
					? {
							...current,
							subtitles: current.subtitles.filter((entry) => entry.id !== subtitle.id)
						}
					: current
			);
			if (!isCurrent(target)) return;
			deleting = null;
			deleteFailure = '';
			failure = '';
			status = `Deleted ${subtitle.relativePath}.`;
		},
		onError: (error, target) => {
			if (!isCurrent(target)) return;
			deleteFailure = error.message;
		}
	}));

	const rows = $derived(sortSubtitles(subtitles.data?.subtitles ?? [], files.map((file) => file.id)));
	const fileName = (fileId: number | null | undefined) =>
		files.find((file) => file.id === fileId)?.relativePath ?? `File ${fileId ?? '?'}`;
</script>

<h2 class="mt-8 text-lg font-semibold">Subtitles</h2>

{#if subtitles.isPending}
	<p class="mt-2 text-muted-foreground">Loading…</p>
{:else if subtitles.isError}
	<p class="mt-2 text-destructive">{subtitles.error.message}</p>
{:else}
	<div class="mt-2 flex flex-wrap items-end gap-3">
		<div class="grid min-w-56 gap-2">
			<Label for="{kind}-language-profile">Language profile</Label>
			{#if manage}
				<Select.Root
					type="single"
					value={subtitles.data.languageProfileId == null
						? 'none'
						: String(subtitles.data.languageProfileId)}
					onValueChange={(value) => {
						status = '';
						setProfile.mutate({
							kind,
							id,
							languageProfileId: value === 'none' ? null : Number(value)
						});
					}}
					disabled={setProfile.isPending}
				>
					<Select.Trigger id="{kind}-language-profile" class="w-full">
						{profileName(subtitles.data.languageProfileId)}
					</Select.Trigger>
					<Select.Content>
						<Select.Group>
							<Select.Item value="none" label="No subtitles wanted" />
							{#each profiles.data ?? [] as profile (profile.id)}
								<Select.Item value={String(profile.id)} label={profile.name} />
							{/each}
						</Select.Group>
					</Select.Content>
				</Select.Root>
			{:else}
				<p id="{kind}-language-profile" class="text-sm">
					{profileName(subtitles.data.languageProfileId)}
				</p>
			{/if}
		</div>
		{#if manage}
			<Button
				variant="outline"
				size="sm"
				disabled={scan.isPending}
				onclick={() => {
					status = '';
					scan.mutate({ kind, id });
				}}
			>
				{scan.isPending ? 'Scanning…' : 'Scan for subtitles'}
			</Button>
		{/if}
	</div>
	{#if failure}
		<p role="alert" class="mt-2 text-sm text-destructive">{failure}</p>
	{/if}
	{#if status}
		<p role="status" class="mt-2 text-sm text-muted-foreground">{status}</p>
	{/if}
	{#if profiles.isError}
		<p class="mt-2 text-sm text-destructive">{profiles.error.message}</p>
	{/if}

	{#if rows.length === 0}
		<p class="mt-2 text-sm text-muted-foreground">
			No subtitle files are recorded for this {kind}{#if manage}. Scan to look next to the
				{fileKind} files again{/if}.
		</p>
	{:else}
		<Table.Root class="mt-2">
			<Table.Header>
				<Table.Row>
					<Table.Head>{kind === 'movie' ? 'Video file' : 'Episode file'}</Table.Head>
					<Table.Head>Language</Table.Head>
					<Table.Head>Kind</Table.Head>
					<Table.Head>Subtitle file</Table.Head>
					<Table.Head>Source</Table.Head>
					<Table.Head class="text-end">Score</Table.Head>
					<Table.Head>Added</Table.Head>
					{#if manage}
						<Table.Head><span class="sr-only">Delete</span></Table.Head>
					{/if}
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each rows as subtitle (subtitle.id)}
					<Table.Row>
						<Table.Cell class="break-all">{fileName(subtitleFileId(subtitle))}</Table.Cell>
						<Table.Cell><code>{subtitle.language}</code></Table.Cell>
						<Table.Cell>{kindLabel(subtitle.kind)}</Table.Cell>
						<Table.Cell class="break-all">{subtitle.relativePath}</Table.Cell>
						<Table.Cell class="text-muted-foreground">{sourceLabel(subtitle)}</Table.Cell>
						<Table.Cell class="text-end tabular-nums">{subtitle.score ?? '—'}</Table.Cell>
						<Table.Cell class="text-muted-foreground">{formatTimestamp(subtitle.addedAt)}</Table.Cell>
						{#if manage}
							<Table.Cell class="text-end">
								<Button
									variant="outline"
									size="xs"
									aria-label={`Delete subtitle ${subtitle.relativePath}`}
									onclick={() => {
										status = '';
										deleteFailure = '';
										deleting = subtitle;
									}}
								>
									Delete
								</Button>
							</Table.Cell>
						{/if}
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}

	{#if manage && files.length > 0}
		<div class="mt-4 grid gap-2">
			<p class="text-sm font-medium">
				Search subtitles for {kind === 'movie' ? 'a video file' : 'an episode file'}
			</p>
			{#each files as file (file.id)}
				<div class="flex flex-wrap items-center gap-3">
					<span class="min-w-0 flex-1 break-all text-sm">{file.relativePath}</span>
					<Button
						variant="outline"
						size="sm"
						aria-label={`Search subtitles for ${file.relativePath}`}
						onclick={() => {
							status = '';
							searchFile = file;
							searchOpen = true;
						}}
					>
						Search subtitles
					</Button>
				</div>
			{/each}
		</div>
	{/if}
{/if}

{#if manage && searchFile}
	{#key searchFile.id}
		<SubtitleSearchDialog
			bind:open={searchOpen}
			{kind}
			{id}
			file={searchFile}
			existing={subtitles.data?.subtitles ?? []}
		/>
	{/key}
{/if}

{#if manage}
	<AlertDialog.Root
		open={deleting !== null}
		onOpenChange={(open) => {
			if (open || remove.isPending) return;
			deleting = null;
			deleteFailure = '';
		}}
	>
		<AlertDialog.Content
			onEscapeKeydown={(event) => {
				if (remove.isPending) event.preventDefault();
			}}
		>
			<AlertDialog.Header>
				<AlertDialog.Title>Delete this subtitle?</AlertDialog.Title>
				<AlertDialog.Description>
					The file <code class="break-all">{deleting?.relativePath}</code> is discarded: moved to
					the recycle bin when one is set, erased when one is not. Its record is removed too.
					This cannot be undone.
				</AlertDialog.Description>
			</AlertDialog.Header>
			{#if deleteFailure}
				<p role="alert" class="text-sm text-destructive">{deleteFailure}</p>
			{/if}
			<AlertDialog.Footer>
				<AlertDialog.Cancel disabled={remove.isPending}>Cancel</AlertDialog.Cancel>
				<AlertDialog.Action
					disabled={remove.isPending || !deleting}
					onclick={(event) => {
						// Stay open until the request answers, so a failure is visible.
						event.preventDefault();
						if (deleting && !remove.isPending) {
							remove.mutate({ kind, id, subtitle: deleting });
						}
					}}
				>
					Delete
				</AlertDialog.Action>
			</AlertDialog.Footer>
		</AlertDialog.Content>
	</AlertDialog.Root>
{/if}
