<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { session } from '#lib/session.svelte.js';
	import {
		candidateFlags,
		candidateKey,
		downloadBody,
		downloadLabel,
		downloadedMessage,
		fileHasSubtitle,
		formatRating,
		isDownloadDisabled,
		kindLabel,
		problemMessage,
		searchLanguageProblem,
		subtitleKinds,
		type MediaKind,
		type Subtitle,
		type SubtitleCandidate,
		type SubtitleKind
	} from '#lib/subtitles.js';

	let {
		open = $bindable(false),
		kind,
		id,
		file,
		existing
	}: {
		open: boolean;
		kind: MediaKind;
		id: number;
		file: { id: number; relativePath: string };
		/** Every subtitle recorded for the movie or show; this dialog reads its file's share. */
		existing: readonly Subtitle[];
	} = $props();

	const canDownload = $derived(session.can('subtitles:manage'));

	let draftLanguage = $state('');
	let draftKind = $state('all');
	let appliedLanguage = $state('');
	let appliedKind = $state<SubtitleKind | null>(null);
	let downloadedKeys = $state<string[]>([]);
	let failures = $state<Record<string, string>>({});
	let downloadedText = $state('');
	interface DownloadInput {
		kind: MediaKind;
		id: number;
		fileId: number;
		candidate: SubtitleCandidate;
	}

	function isCurrent(input: { kind: MediaKind; id: number; fileId: number }): boolean {
		return input.kind === kind && input.id === id && input.fileId === file.id;
	}

	// Start from an unfiltered search each time the dialog opens.
	$effect(() => {
		if (!open) return;
		draftLanguage = '';
		draftKind = 'all';
		appliedLanguage = '';
		appliedKind = null;
		downloadedKeys = [];
		failures = {};
		downloadedText = '';
	});

	const languageProblem = $derived(searchLanguageProblem(draftLanguage));

	const search = createQuery(() => ({
		queryKey: [
			kind,
			id,
			'files',
			file.id,
			'subtitles',
			'search',
			appliedLanguage,
			appliedKind
		],
		enabled: open && canDownload,
		retry: false,
		gcTime: 0,
		refetchOnWindowFocus: false,
		queryFn: async () => {
			const query = {
				...(appliedLanguage ? { language: appliedLanguage } : {}),
				...(appliedKind ? { kind: appliedKind } : {})
			};
			if (kind === 'movie') {
				const { data, error } = await api.GET('/api/v1/movies/{id}/files/{fid}/subtitles/search', {
					params: { path: { id, fid: file.id }, query }
				});
				if (!data) throw new Error(problemMessage(error ?? {}));
				return data;
			}
			const { data, error } = await api.GET('/api/v1/shows/{id}/files/{fid}/subtitles/search', {
				params: { path: { id, fid: file.id }, query }
			});
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		}
	}));

	const queryClient = useQueryClient();
	const download = createMutation(() => ({
		mutationFn: async ({
			kind: targetKind,
			id: targetId,
			fileId,
			candidate
		}: DownloadInput) => {
			if (targetKind === 'movie') {
				const { data, error } = await api.POST(
					'/api/v1/movies/{id}/files/{fid}/subtitles/download',
					{
						params: { path: { id: targetId, fid: fileId } },
						body: downloadBody(candidate)
					}
				);
				if (!data) throw new Error(problemMessage(error ?? {}));
				return data;
			}
			const { data, error } = await api.POST(
				'/api/v1/shows/{id}/files/{fid}/subtitles/download',
				{
					params: { path: { id: targetId, fid: fileId } },
					body: downloadBody(candidate)
				}
			);
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		},
		onSuccess: async (subtitle, input) => {
			if (isCurrent(input)) {
				const key = candidateKey(input.candidate);
				if (!downloadedKeys.includes(key)) downloadedKeys = [...downloadedKeys, key];
				failures[key] = '';
				downloadedText = downloadedMessage(subtitle);
			}
			await queryClient.invalidateQueries({
				queryKey: [input.kind, input.id, 'subtitles']
			});
		},
		onError: (error, input) => {
			if (!isCurrent(input)) return;
			failures[candidateKey(input.candidate)] = error.message;
		}
	}));

	function applySearch() {
		if (languageProblem) return;
		const language = draftLanguage.trim();
		const kind = subtitleKinds.some((choice) => choice.value === draftKind)
			? (draftKind as SubtitleKind)
			: null;
		downloadedText = '';
		if (language === appliedLanguage && kind === appliedKind) {
			void search.refetch();
		} else {
			appliedLanguage = language;
			appliedKind = kind;
		}
	}

	const kindName = (value: string | null) =>
		value === null ? 'All kinds' : kindLabel(value);
</script>

<Dialog.Root bind:open>
	<Dialog.Content class="max-h-[90svh] overflow-y-auto sm:max-w-4xl">
		<Dialog.Header>
			<Dialog.Title>Search subtitles</Dialog.Title>
			<Dialog.Description>
				Candidates for <code class="break-all">{file.relativePath}</code>. A manual choice may
				go below the minimum score and may be a machine translation.
			</Dialog.Description>
		</Dialog.Header>

		<div class="flex flex-wrap items-end gap-4">
			<div class="grid gap-2">
				<Label for="subtitle-search-language">Language</Label>
				<Input
					id="subtitle-search-language"
					class="w-56"
					placeholder="All languages"
					bind:value={draftLanguage}
					onkeydown={(event) => {
						if (event.key === 'Enter') applySearch();
					}}
				/>
			</div>
			<div class="grid gap-2">
				<Label for="subtitle-search-kind">Kind</Label>
				<Select.Root
					type="single"
					value={draftKind}
					onValueChange={(value) => (draftKind = value)}
				>
					<Select.Trigger id="subtitle-search-kind" class="w-56">
						{kindName(draftKind === 'all' ? null : draftKind)}
					</Select.Trigger>
					<Select.Content>
						<Select.Group>
							<Select.Item value="all" label="All kinds" />
							{#each subtitleKinds as kind (kind.value)}
								<Select.Item value={kind.value} label={kind.label} />
							{/each}
						</Select.Group>
					</Select.Content>
				</Select.Root>
			</div>
			<Button
				variant="outline"
				onclick={applySearch}
				disabled={!!languageProblem || search.isFetching}
			>
				Search
			</Button>
		</div>

		{#if languageProblem}
			<p role="alert" class="text-sm text-destructive">{languageProblem}</p>
		{/if}
		{#if search.isError}
			<p role="alert" class="text-sm text-destructive">{search.error.message}</p>
		{/if}
		{#if downloadedText}
			<p role="status" class="text-sm text-muted-foreground">{downloadedText}</p>
		{/if}

		{#if search.isFetching}
			<p role="status" class="text-sm text-muted-foreground">Searching…</p>
		{:else if search.data}
			<Table.Root>
				<Table.Header>
					<Table.Row>
						<Table.Head>Release</Table.Head>
						<Table.Head>Language</Table.Head>
						<Table.Head>Kind</Table.Head>
						<Table.Head class="text-end">Score</Table.Head>
						<Table.Head class="text-end">Downloads</Table.Head>
						<Table.Head class="text-end">Rating</Table.Head>
						{#if canDownload}
							<Table.Head><span class="sr-only">Download</span></Table.Head>
						{/if}
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each search.data as candidate (candidateKey(candidate))}
						{@const key = candidateKey(candidate)}
						{@const downloaded = downloadedKeys.includes(key)}
						{@const pending =
							download.isPending &&
							download.variables !== undefined &&
							candidateKey(download.variables.candidate) === key}
						{@const alreadyPresent = fileHasSubtitle(
							existing,
							file.id,
							candidate.language,
							candidate.kind
						)}
						<Table.Row>
							<Table.Cell class="max-w-md whitespace-normal break-all">
								{candidate.release}
								<div class="mt-1 flex flex-wrap gap-1">
									{#each candidateFlags(candidate) as flag (flag)}
										<Badge variant="secondary">{flag}</Badge>
									{/each}
								</div>
								{#if alreadyPresent && !downloaded}
									<p class="mt-1 text-xs text-muted-foreground">
										This file already has this language and kind.
									</p>
								{/if}
								{#if failures[key]}
									<p role="alert" class="mt-1 text-xs text-destructive">{failures[key]}</p>
								{/if}
							</Table.Cell>
							<Table.Cell><code>{candidate.language}</code></Table.Cell>
							<Table.Cell>{kindLabel(candidate.kind)}</Table.Cell>
							<Table.Cell class="text-end tabular-nums">{candidate.score}</Table.Cell>
							<Table.Cell class="text-end tabular-nums">{candidate.downloadCount}</Table.Cell>
							<Table.Cell class="text-end tabular-nums">
								{formatRating(candidate.rating)}
							</Table.Cell>
							{#if canDownload}
								<Table.Cell class="text-end">
									<Button
										size="xs"
										disabled={isDownloadDisabled(downloaded, pending, alreadyPresent)}
										aria-label={`Download ${candidate.release}`}
										onclick={() => {
											failures[key] = '';
											download.mutate({ kind, id, fileId: file.id, candidate });
										}}
									>
										{downloadLabel(downloaded, pending)}
									</Button>
								</Table.Cell>
							{/if}
						</Table.Row>
					{:else}
						<Table.Row>
							<Table.Cell
								colspan={canDownload ? 7 : 6}
								class="text-center text-muted-foreground"
							>
								No subtitles found.
							</Table.Cell>
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
		{/if}
	</Dialog.Content>
</Dialog.Root>
