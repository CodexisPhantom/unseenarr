<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';
	import { resolve } from '$app/paths';
	import ChevronLeftIcon from '@lucide/svelte/icons/chevron-left';
	import ChevronRightIcon from '@lucide/svelte/icons/chevron-right';
	import FilmIcon from '@lucide/svelte/icons/film';
	import TvIcon from '@lucide/svelte/icons/tv';
	import { api } from '#lib/api/client.js';
	import {
		CELL_EVENT_LIMIT,
		addMonths,
		dayLabel,
		dayOfMonth,
		eventCellLabel,
		eventKey,
		eventKindLabel,
		eventMeta,
		eventsInMonth,
		gridRange,
		groupEventsByDay,
		initialSelection,
		monthGrid,
		monthKey,
		monthLabel,
		monthOf,
		todayIso,
		weekdays,
		type CalendarEvent,
		type Month
	} from '#lib/calendar.js';
	import NoAccess from '#lib/components/no-access.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { posterUrl } from '#lib/library.js';
	import { session } from '#lib/session.svelte.js';
	import { cn } from '#lib/utils.js';

	const read = $derived(session.can('library:read'));
	const today = todayIso();
	const initialMonth = monthOf(today);

	let view = $state<'month' | 'list'>('month');
	let cursor = $state<Month>(initialMonth);
	let selected = $state(initialSelection(initialMonth, today));

	const grid = $derived(monthGrid(cursor));
	const gridDays = $derived(grid.flat());
	const range = $derived(gridRange(cursor));
	const cursorKey = $derived(monthKey(cursor));
	const isCurrentMonth = $derived(cursorKey === monthKey(monthOf(today)));

	const calendar = createQuery(() => ({
		queryKey: ['calendar', range.start, range.end],
		enabled: read,
		queryFn: async () => {
			const { data, error } = await api.GET('/api/v1/calendar', {
				params: { query: { start: range.start, end: range.end } }
			});
			if (!data) throw new Error(error?.detail ?? 'The calendar could not be loaded.');
			return data;
		}
	}));

	const allEvents = $derived(calendar.data ?? []);
	const monthEvents = $derived(eventsInMonth(allEvents, cursor));
	const monthGroups = $derived(groupEventsByDay(monthEvents));
	const dayEvents = $derived(
		new Map(groupEventsByDay(allEvents).map((group) => [group.day, group.events]))
	);
	const selectedEvents = $derived(dayEvents.get(selected) ?? []);

	function countLabel(count: number): string {
		return count === 1 ? '1 event' : `${count} events`;
	}

	function stepMonth(delta: number) {
		cursor = addMonths(cursor, delta);
		selected = initialSelection(cursor, today);
	}

	function goToday() {
		cursor = monthOf(today);
		selected = today;
	}

	function eventHref(event: CalendarEvent): string {
		return event.kind === 'movie'
			? resolve('/(app)/library/[id]', { id: String(event.movieId) })
			: resolve('/(app)/shows/[id]', { id: String(event.showId) });
	}
</script>

{#snippet eventRow(event: CalendarEvent)}
	{@const href = eventHref(event)}
	{@const poster = posterUrl(event.posterPath, 92)}
	<div class="flex items-center gap-3 py-2.5">
		<a
			href={href}
			tabindex="-1"
			aria-hidden="true"
			class="block shrink-0 overflow-hidden rounded-md border bg-muted"
		>
			{#if poster}
				<img
					src={poster}
					alt=""
					loading="lazy"
					decoding="async"
					width="46"
					height="69"
					class="h-[69px] w-[46px] object-cover"
				/>
			{:else}
				<span class="flex h-[69px] w-[46px] items-center justify-center text-muted-foreground">
					{#if event.kind === 'movie'}
						<FilmIcon class="size-5" />
					{:else}
						<TvIcon class="size-5" />
					{/if}
				</span>
			{/if}
		</a>
		<div class="min-w-0 flex-1">
			<div class="flex flex-wrap items-center gap-2">
				<a
					href={href}
					class="min-w-0 max-w-full truncate text-sm font-medium hover:underline"
				>
					{event.title}
				</a>
				<Badge variant={event.kind === 'movie' ? 'secondary' : 'outline'}>
					{eventKindLabel(event)}
				</Badge>
			</div>
			<p class="mt-1 text-xs text-muted-foreground">{eventMeta(event)}</p>
		</div>
	</div>
{/snippet}

<svelte:head>
	<title>Calendar · Unseenarr</title>
</svelte:head>

{#if !read}
	<NoAccess anyOf={['library:read']} />
{:else}
	<div class="flex flex-wrap items-end justify-between gap-2">
		<div>
			<h1 class="text-2xl font-semibold">
				Calendar
				{#if calendar.data}
					<span class="text-base font-normal text-muted-foreground">
						{monthEvents.length === 1
							? '1 event this month'
							: `${monthEvents.length} events this month`}
					</span>
				{/if}
			</h1>
			<p class="mt-1 text-sm text-muted-foreground">
				Movie releases and episode air dates from your libraries.
			</p>
		</div>
		<div class="flex gap-1" role="group" aria-label="Calendar view">
			<Button
				size="sm"
				variant={view === 'month' ? 'default' : 'outline'}
				aria-pressed={view === 'month'}
				onclick={() => (view = 'month')}
			>
				Month
			</Button>
			<Button
				size="sm"
				variant={view === 'list' ? 'default' : 'outline'}
				aria-pressed={view === 'list'}
				onclick={() => (view = 'list')}
			>
				List
			</Button>
		</div>
	</div>

	<div class="mt-4 flex flex-wrap items-center justify-between gap-2">
		<div class="flex flex-wrap items-center gap-1">
			<Button variant="outline" size="icon" aria-label="Previous month" onclick={() => stepMonth(-1)}>
				<ChevronLeftIcon />
			</Button>
			<h2 class="min-w-36 text-center text-lg font-semibold sm:min-w-44">
				{monthLabel(cursor)}
			</h2>
			<Button variant="outline" size="icon" aria-label="Next month" onclick={() => stepMonth(1)}>
				<ChevronRightIcon />
			</Button>
			<Button
				variant="outline"
				size="sm"
				class="ml-1"
				disabled={isCurrentMonth && selected === today}
				onclick={goToday}
			>
				Today
			</Button>
		</div>
		<div class="flex flex-wrap items-center gap-3 text-xs text-muted-foreground" role="group" aria-label="Legend">
			<span class="flex items-center gap-1.5">
				<span class="size-2 rounded-full bg-primary" aria-hidden="true"></span>
				Movie release
			</span>
			<span class="flex items-center gap-1.5">
				<span class="size-2 rounded-full bg-foreground/50" aria-hidden="true"></span>
				Episode air date
			</span>
		</div>
	</div>

	{#if calendar.isPending}
		<p class="mt-6 text-muted-foreground">Loading…</p>
	{:else if calendar.isError}
		<p role="alert" class="mt-6 text-destructive">{calendar.error.message}</p>
	{:else if view === 'month'}
		<div class="mt-4 overflow-hidden rounded-xl border bg-border">
			<div class="grid grid-cols-7 gap-px">
				{#each weekdays as weekday (weekday)}
					<div class="bg-muted/60 px-1 py-2 text-center text-xs font-medium text-muted-foreground">
						{weekday}
					</div>
				{/each}
			</div>
			<div class="grid grid-cols-7 gap-px">
				{#each gridDays as day (day)}
					{@const inMonth = day.startsWith(`${cursorKey}-`)}
					{@const events = dayEvents.get(day) ?? []}
					{@const isToday = day === today}
					{@const isSelected = day === selected}
					<div
						class={cn(
							'flex min-h-16 min-w-0 flex-col bg-background p-1 sm:min-h-28 sm:p-1.5',
							!inMonth && 'bg-muted/30'
						)}
					>
						<button
							type="button"
							class={cn(
								'flex w-full flex-1 flex-col items-center justify-start gap-1 rounded-md py-0.5 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 sm:flex-initial sm:flex-row sm:items-start',
								isSelected && 'bg-muted/70'
							)}
							aria-pressed={isSelected}
							aria-current={isToday ? 'date' : undefined}
							aria-label={`${dayLabel(day)}, ${countLabel(events.length)}`}
							onclick={() => (selected = day)}
						>
							<span
								class={cn(
									'inline-flex size-7 shrink-0 items-center justify-center rounded-md text-xs tabular-nums sm:text-sm',
									isToday && 'bg-primary font-semibold text-primary-foreground',
									!isToday && isSelected && 'bg-foreground font-semibold text-background',
									!inMonth && !isToday && !isSelected && 'text-muted-foreground/60'
								)}
							>
								{dayOfMonth(day)}
							</span>
							<span
								class="flex w-full min-w-0 flex-wrap items-center justify-center gap-0.5 sm:hidden"
								aria-hidden="true"
							>
								{#each events.slice(0, CELL_EVENT_LIMIT) as event (eventKey(event))}
									<span
										class={cn(
											'size-1.5 rounded-full',
											event.kind === 'movie' ? 'bg-primary' : 'bg-foreground/50'
										)}
									></span>
								{/each}
								{#if events.length > CELL_EVENT_LIMIT}
									<span class="text-[10px] leading-none text-muted-foreground">
										+{events.length - CELL_EVENT_LIMIT}
									</span>
								{/if}
							</span>
						</button>
						<ul class="mt-1 hidden min-w-0 flex-col gap-0.5 sm:flex">
							{#each events.slice(0, CELL_EVENT_LIMIT) as event (eventKey(event))}
								<li class="min-w-0">
									<a
										href={eventHref(event)}
										class="flex min-w-0 items-center gap-1.5 rounded-sm px-0.5 py-0.5 text-[11px] leading-4 text-muted-foreground hover:bg-muted hover:text-foreground"
										title={`${eventCellLabel(event)}: ${eventMeta(event)}`}
										aria-label={`${event.title}: ${eventMeta(event)}`}
									>
										<span
											class={cn(
												'size-1.5 shrink-0 rounded-full',
												event.kind === 'movie' ? 'bg-primary' : 'bg-foreground/50'
											)}
											aria-hidden="true"
										></span>
										<span class="truncate">{eventCellLabel(event)}</span>
									</a>
								</li>
							{/each}
							{#if events.length > CELL_EVENT_LIMIT}
								<li>
									<button
										type="button"
										class="px-0.5 text-[11px] leading-4 text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
										aria-label={`Show all ${countLabel(events.length)} on ${dayLabel(day)}`}
										onclick={() => (selected = day)}
									>
										+{events.length - CELL_EVENT_LIMIT} more
									</button>
								</li>
							{/if}
						</ul>
					</div>
				{/each}
			</div>
		</div>

		<section class="mt-4 rounded-xl border p-3 sm:p-4" aria-labelledby="selected-day-heading">
			<div class="flex flex-wrap items-baseline justify-between gap-2">
				<h2 id="selected-day-heading" class="text-base font-semibold">{dayLabel(selected)}</h2>
				<span class="text-xs text-muted-foreground">{countLabel(selectedEvents.length)}</span>
			</div>
			{#if selectedEvents.length === 0}
				<p class="mt-2 text-sm text-muted-foreground">No releases or episodes on this day.</p>
			{:else}
				<ul class="mt-2 flex flex-col divide-y">
					{#each selectedEvents as event (eventKey(event))}
						<li>{@render eventRow(event)}</li>
					{/each}
				</ul>
			{/if}
		</section>
	{:else}
		{#if monthGroups.length === 0}
			<p class="mt-6 text-muted-foreground">
				No releases or episode air dates in {monthLabel(cursor)}.
			</p>
		{:else}
			<div class="mt-4 flex flex-col gap-4">
				{#each monthGroups as group (group.day)}
					<section
						class="overflow-hidden rounded-xl border"
						aria-labelledby={`day-${group.day}`}
					>
						<div class="flex flex-wrap items-baseline justify-between gap-2 border-b bg-muted/40 px-3 py-2 sm:px-4">
							<h2 id={`day-${group.day}`} class="text-sm font-semibold">
								{dayLabel(group.day)}
							</h2>
							<span class="text-xs text-muted-foreground">
								{countLabel(group.events.length)}
							</span>
						</div>
						<ul class="flex flex-col divide-y px-3 sm:px-4">
							{#each group.events as event (eventKey(event))}
								<li>{@render eventRow(event)}</li>
							{/each}
						</ul>
					</section>
				{/each}
			</div>
		{/if}
	{/if}
{/if}
