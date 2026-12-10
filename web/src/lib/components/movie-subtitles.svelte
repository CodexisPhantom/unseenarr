<script lang="ts">
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { formatDate } from '#lib/library.js';
	import { session } from '#lib/session.svelte.js';
	import {
		kindLabel,
		problemMessage,
		scanFinishedMessage,
		sortSubtitles,
		sourceLabel,
		type MovieSubtitles
	} from '#lib/subtitles.js';

	let {
		movieId,
		files
	}: {
		movieId: number;
		files: readonly { id: number; relativePath: string }[];
	} = $props();

	const read = $derived(session.can('library:read'));
	const manage = $derived(session.can('subtitles:manage'));
	let failure = $state('');
	let scanStatus = $state('');

	const subtitles = createQuery(() => ({
		queryKey: ['movie', movieId, 'subtitles'],
		enabled: read && Number.isInteger(movieId),
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/movies/{id}/subtitles', {
				params: { path: { id: movieId } }
			});
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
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

	const queryClient = useQueryClient();

	function profileName(profileId: number | null | undefined): string {
		if (profileId == null) return 'No subtitles wanted';
		return profiles.data?.find((profile) => profile.id === profileId)?.name ?? `Profile ${profileId}`;
	}

	const scan = createMutation(() => ({
		mutationFn: async () => {
			const { data, error } = await api.POST('/api/v1/movies/{id}/subtitles/scan', {
				params: { path: { id: movieId } }
			});
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		},
		onSuccess: (data: MovieSubtitles) => {
			failure = '';
			scanStatus = scanFinishedMessage(data.subtitles.length);
			queryClient.setQueryData<MovieSubtitles>(['movie', movieId, 'subtitles'], data);
		},
		onError: (error) => {
			failure = error.message;
			scanStatus = '';
		}
	}));

	const setProfile = createMutation(() => ({
		mutationFn: async (languageProfileId: number | null) => {
			const { data, error } = await api.PUT('/api/v1/movies/{id}/language-profile', {
				params: { path: { id: movieId } },
				body: { languageProfileId }
			});
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		},
		onSuccess: (data: MovieSubtitles) => {
			failure = '';
			scanStatus = '';
			queryClient.setQueryData<MovieSubtitles>(['movie', movieId, 'subtitles'], data);
		},
		onError: (error) => (failure = error.message)
	}));

	const rows = $derived(sortSubtitles(subtitles.data?.subtitles ?? [], files.map((file) => file.id)));
	const fileName = (fileId: number) =>
		files.find((file) => file.id === fileId)?.relativePath ?? `File ${fileId}`;
</script>

<h2 class="mt-8 text-lg font-semibold">Subtitles</h2>

{#if subtitles.isPending}
	<p class="mt-2 text-muted-foreground">Loading…</p>
{:else if subtitles.isError}
	<p class="mt-2 text-destructive">{subtitles.error.message}</p>
{:else}
	<div class="mt-2 flex flex-wrap items-end gap-3">
		<div class="grid min-w-56 gap-2">
			<Label for="movie-language-profile">Language profile</Label>
			{#if manage}
				<Select.Root
					type="single"
					value={subtitles.data.languageProfileId == null
						? 'none'
						: String(subtitles.data.languageProfileId)}
					onValueChange={(value) => {
						scanStatus = '';
						setProfile.mutate(value === 'none' ? null : Number(value));
					}}
					disabled={setProfile.isPending}
				>
					<Select.Trigger id="movie-language-profile" class="w-full">
						{profileName(subtitles.data.languageProfileId)}
					</Select.Trigger>
					<Select.Content>
						<Select.Item value="none" label="No subtitles wanted" />
						{#each profiles.data ?? [] as profile (profile.id)}
							<Select.Item value={String(profile.id)} label={profile.name} />
						{/each}
					</Select.Content>
				</Select.Root>
			{:else}
				<p id="movie-language-profile" class="text-sm">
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
					scanStatus = '';
					scan.mutate();
				}}
			>
				{scan.isPending ? 'Scanning…' : 'Scan for subtitles'}
			</Button>
		{/if}
	</div>
	{#if failure}
		<p role="alert" class="mt-2 text-sm text-destructive">{failure}</p>
	{/if}
	{#if scanStatus}
		<p role="status" class="mt-2 text-sm text-muted-foreground">{scanStatus}</p>
	{/if}
	{#if profiles.isError}
		<p class="mt-2 text-sm text-destructive">{profiles.error.message}</p>
	{/if}

	{#if rows.length === 0}
		<p class="mt-2 text-sm text-muted-foreground">
			No subtitle files are recorded for this movie{#if manage}. Scan to look next to the video
				files again{/if}.
		</p>
	{:else}
		<Table.Root class="mt-2">
			<Table.Header>
				<Table.Row>
					<Table.Head>Video file</Table.Head>
					<Table.Head>Language</Table.Head>
					<Table.Head>Kind</Table.Head>
					<Table.Head>Subtitle file</Table.Head>
					<Table.Head>Source</Table.Head>
					<Table.Head class="text-end">Score</Table.Head>
					<Table.Head>Added</Table.Head>
				</Table.Row>
			</Table.Header>
			<Table.Body>
				{#each rows as subtitle (subtitle.id)}
					<Table.Row>
						<Table.Cell class="break-all">{fileName(subtitle.movieFileId)}</Table.Cell>
						<Table.Cell><code>{subtitle.language}</code></Table.Cell>
						<Table.Cell>{kindLabel(subtitle.kind)}</Table.Cell>
						<Table.Cell class="break-all">{subtitle.relativePath}</Table.Cell>
						<Table.Cell class="text-muted-foreground">{sourceLabel(subtitle)}</Table.Cell>
						<Table.Cell class="text-end tabular-nums">{subtitle.score ?? '—'}</Table.Cell>
						<Table.Cell class="text-muted-foreground">{formatDate(subtitle.addedAt)}</Table.Cell>
					</Table.Row>
				{/each}
			</Table.Body>
		</Table.Root>
	{/if}
{/if}
