<script lang="ts">
	import ActivityIcon from '@lucide/svelte/icons/activity';
	import BanIcon from '@lucide/svelte/icons/ban';
	import BellIcon from '@lucide/svelte/icons/bell';
	import CalendarIcon from '@lucide/svelte/icons/calendar';
	import CaptionsIcon from '@lucide/svelte/icons/captions';
	import BookOpenIcon from '@lucide/svelte/icons/book-open';
	import ClipboardListIcon from '@lucide/svelte/icons/clipboard-list';
	import CircleCheckIcon from '@lucide/svelte/icons/circle-check';
	import ClockIcon from '@lucide/svelte/icons/clock';
	import FileCodeIcon from '@lucide/svelte/icons/file-code';
	import ImportIcon from '@lucide/svelte/icons/folder-input';
	import MessageCircleIcon from '@lucide/svelte/icons/message-circle';
	import InboxIcon from '@lucide/svelte/icons/inbox';
	import LanguagesIcon from '@lucide/svelte/icons/languages';
	import LayersIcon from '@lucide/svelte/icons/layers';
	import LibraryIcon from '@lucide/svelte/icons/library';
	import ListChecksIcon from '@lucide/svelte/icons/list-checks';
	import PlusIcon from '@lucide/svelte/icons/plus';
	import RulerIcon from '@lucide/svelte/icons/ruler';
	import SearchIcon from '@lucide/svelte/icons/search';
	import ShieldIcon from '@lucide/svelte/icons/shield';
	import TagIcon from '@lucide/svelte/icons/tags';
	import TvIcon from '@lucide/svelte/icons/tv';
	import UsersIcon from '@lucide/svelte/icons/users';
	import SlidersIcon from '@lucide/svelte/icons/sliders-horizontal';
	import ServerIcon from '@lucide/svelte/icons/server';
	import SettingsIcon from '@lucide/svelte/icons/settings';
	import SproutIcon from '@lucide/svelte/icons/sprout';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import CableIcon from '@lucide/svelte/icons/cable';
	import WorkflowIcon from '@lucide/svelte/icons/workflow';
	import { afterNavigate } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import Logo from '#lib/components/logo.svelte';
	import * as Sidebar from '#lib/components/ui/sidebar/index.js';
	import UserMenu from '#lib/components/user-menu.svelte';
	import { activeEntry, navEntries, navGroups, type NavPath } from '#lib/nav.js';
	import { session } from '#lib/session.svelte.js';
	import type { Component } from 'svelte';

	const icons: Record<NavPath, Component> = {
		library: LibraryIcon,
		shows: TvIcon,
		calendar: CalendarIcon,
		collections: LayersIcon,
		wanted: ListChecksIcon,
		search: SearchIcon,
		add: PlusIcon,
		assistant: MessageCircleIcon,
		automations: WorkflowIcon,
		approvals: CircleCheckIcon,
		'my-requests': ClipboardListIcon,
		requests: InboxIcon,
		import: ImportIcon,
		activity: ActivityIcon,
		seeding: SproutIcon,
		'cross-seed': RefreshCwIcon,
		settings: SettingsIcon,
		'settings/profiles': SlidersIcon,
		'settings/quality-sizes': RulerIcon,
		'settings/custom-formats': FileCodeIcon,
		'settings/trash-guides': BookOpenIcon,
		'settings/indexers': SearchIcon,
		'settings/indexer-sync': CableIcon,
		'settings/notifications': BellIcon,
		'settings/language-profiles': CaptionsIcon,
		'settings/server-addresses': ServerIcon,
		'settings/subtitles': LanguagesIcon,
		'settings/tags': TagIcon,
		'settings/import-exclusions': BanIcon,
		users: UsersIcon,
		roles: ShieldIcon,
		system: ServerIcon,
		'system/tasks': ClockIcon
	};

	const hrefs: Record<NavPath, string> = {
		'library': resolve('library'),
		'shows': resolve('shows'),
		'calendar': resolve('calendar'),
		'collections': resolve('collections'),
		'wanted': resolve('wanted'),
		'search': resolve('search'),
		'add': resolve('add'),
		'assistant': resolve('assistant'),
		'automations': resolve('automations'),
		'approvals': resolve('approvals'),
		'my-requests': resolve('my-requests'),
		'requests': resolve('requests'),
		'import': resolve('import'),
		'activity': resolve('activity'),
		'seeding': resolve('seeding'),
		'cross-seed': resolve('cross-seed'),
		'settings': resolve('settings'),
		'settings/profiles': resolve('settings/profiles'),
		'settings/quality-sizes': resolve('settings/quality-sizes'),
		'settings/custom-formats': resolve('settings/custom-formats'),
		'settings/trash-guides': resolve('settings/trash-guides'),
		'settings/indexers': resolve('settings/indexers'),
		'settings/indexer-sync': resolve('settings/indexer-sync'),
		'settings/notifications': resolve('settings/notifications'),
		'settings/language-profiles': resolve('settings/language-profiles'),
		'settings/server-addresses': resolve('settings/server-addresses'),
		'settings/subtitles': resolve('settings/subtitles'),
		'settings/tags': resolve('settings/tags'),
		'settings/import-exclusions': resolve('settings/import-exclusions'),
		'users': resolve('users'),
		'roles': resolve('roles'),
		'system': resolve('system'),
		'system/tasks': resolve('system/tasks')
	};

	// Presentation only: hidden entries still answer 403 from the API.
	const visible = $derived(navEntries.filter((entry) => session.canAny(entry.anyOf)));
	const groups = $derived(
		navGroups
			.map((group) => ({
				title: group.title,
				entries: visible.filter((entry) => group.paths.includes(entry.path))
			}))
			.filter((group) => group.entries.length > 0)
	);
	const active = $derived(activeEntry(page.url.pathname.slice(resolve('').length), visible));

	const sidebar = Sidebar.useSidebar();
	// On a phone the sidebar is a sheet; close it after a navigation.
	afterNavigate(() => sidebar.setOpenMobile(false));
</script>

<Sidebar.Root collapsible="icon">
	<!-- Same height as the page header, so the two rules form one line. -->
	<Sidebar.Header class="h-12 justify-center border-b">
		<Sidebar.Menu>
			<Sidebar.MenuItem>
				<Sidebar.MenuButton
					size="lg"
					class="h-8 group-data-[collapsible=icon]:justify-center"
				>
					{#snippet child({ props })}
						<a href={resolve('')} {...props}>
							<Logo class="size-7 shrink-0" />
							<span
								class="font-heading text-base font-semibold tracking-tight group-data-[collapsible=icon]:hidden"
							>
								Unseenarr
							</span>
						</a>
					{/snippet}
				</Sidebar.MenuButton>
			</Sidebar.MenuItem>
		</Sidebar.Menu>
	</Sidebar.Header>
	<!-- The vendored content clips on the icon rail, which hides the last entries on a short window. -->
	<Sidebar.Content class="py-1 group-data-[collapsible=icon]:overflow-auto">
		{#each groups as group (group.title)}
			<!-- On the icon rail the labels are hidden, so a rule separates the groups. -->
			<Sidebar.Group class="py-1.5 group-data-[collapsible=icon]:not-first:border-t">
				<Sidebar.GroupLabel>{group.title}</Sidebar.GroupLabel>
				<Sidebar.GroupContent>
					<Sidebar.Menu class="gap-0.5">
						{#each group.entries as entry (entry.path)}
							{@const Icon = icons[entry.path]}
							{@const current = entry.path === active?.path}
							<Sidebar.MenuItem>
								<Sidebar.MenuButton
									isActive={current}
									tooltipContent={entry.title}
									class="relative text-sidebar-foreground/70 before:absolute before:inset-y-0 before:left-0 before:w-0.5 data-active:bg-sidebar-primary/10 data-active:text-sidebar-foreground data-active:before:bg-sidebar-primary data-active:hover:bg-sidebar-primary/15 data-active:[&_svg]:text-sidebar-primary"
								>
									{#snippet child({ props })}
										<a
											href={hrefs[entry.path]}
											aria-current={current ? 'page' : undefined}
											{...props}
										>
											<Icon />
											<span>{entry.title}</span>
										</a>
									{/snippet}
								</Sidebar.MenuButton>
							</Sidebar.MenuItem>
						{/each}
					</Sidebar.Menu>
				</Sidebar.GroupContent>
			</Sidebar.Group>
		{/each}
	</Sidebar.Content>
	<Sidebar.Footer class="border-t">
		<UserMenu />
	</Sidebar.Footer>
	<Sidebar.Rail />
</Sidebar.Root>
