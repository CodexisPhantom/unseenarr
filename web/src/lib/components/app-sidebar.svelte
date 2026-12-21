<script lang="ts">
	import ActivityIcon from '@lucide/svelte/icons/activity';
	import BellIcon from '@lucide/svelte/icons/bell';
	import CaptionsIcon from '@lucide/svelte/icons/captions';
	import BookOpenIcon from '@lucide/svelte/icons/book-open';
	import ClipboardListIcon from '@lucide/svelte/icons/clipboard-list';
	import ClockIcon from '@lucide/svelte/icons/clock';
	import FileCodeIcon from '@lucide/svelte/icons/file-code';
	import ImportIcon from '@lucide/svelte/icons/folder-input';
	import MessageCircleIcon from '@lucide/svelte/icons/message-circle';
	import InboxIcon from '@lucide/svelte/icons/inbox';
	import LanguagesIcon from '@lucide/svelte/icons/languages';
	import LayersIcon from '@lucide/svelte/icons/layers';
	import LibraryIcon from '@lucide/svelte/icons/library';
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
	import { afterNavigate } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import Logo from '#lib/components/logo.svelte';
	import * as Sidebar from '#lib/components/ui/sidebar/index.js';
	import UserMenu from '#lib/components/user-menu.svelte';
	import { navEntries } from '#lib/nav.js';
	import { session } from '#lib/session.svelte.js';

	const icons = {
		library: LibraryIcon,
		shows: TvIcon,
		collections: LayersIcon,
		add: PlusIcon,
		assistant: MessageCircleIcon,
		'my-requests': ClipboardListIcon,
		requests: InboxIcon,
		import: ImportIcon,
		activity: ActivityIcon,
		settings: SettingsIcon,
		'settings/profiles': SlidersIcon,
		'settings/quality-sizes': RulerIcon,
		'settings/custom-formats': FileCodeIcon,
		'settings/trash-guides': BookOpenIcon,
		'settings/indexers': SearchIcon,
		'settings/notifications': BellIcon,
		'settings/language-profiles': CaptionsIcon,
		'settings/subtitles': LanguagesIcon,
		'settings/tags': TagIcon,
		users: UsersIcon,
		roles: ShieldIcon,
		system: ServerIcon,
		'system/tasks': ClockIcon
	} as const;

	// Presentation only: hidden entries still answer 403 from the API.
	const entries = $derived(
		navEntries
			.filter((entry) => session.canAny(entry.anyOf))
			.map((entry) => ({
				title: entry.title,
				href: resolve(entry.path as keyof typeof icons),
				icon: icons[entry.path as keyof typeof icons]
			}))
	);

	const sidebar = Sidebar.useSidebar();
	// On a phone the sidebar is a sheet; close it after a navigation.
	afterNavigate(() => sidebar.setOpenMobile(false));
</script>

<Sidebar.Root collapsible="icon">
	<Sidebar.Header>
		<Sidebar.Menu>
			<Sidebar.MenuItem>
				<Sidebar.MenuButton size="lg">
					{#snippet child({ props })}
						<a href={resolve('')} {...props}>
							<Logo class="size-8" />
							<span class="font-semibold">Unseenarr</span>
						</a>
					{/snippet}
				</Sidebar.MenuButton>
			</Sidebar.MenuItem>
		</Sidebar.Menu>
	</Sidebar.Header>
	<Sidebar.Content>
		<Sidebar.Group>
			<Sidebar.GroupContent>
				<Sidebar.Menu>
					{#each entries as entry (entry.href)}
						<Sidebar.MenuItem>
							<Sidebar.MenuButton
								isActive={page.url.pathname.startsWith(entry.href)}
								tooltipContent={entry.title}
							>
								{#snippet child({ props })}
									<a href={entry.href} {...props}>
										<entry.icon />
										<span>{entry.title}</span>
									</a>
								{/snippet}
							</Sidebar.MenuButton>
						</Sidebar.MenuItem>
					{/each}
				</Sidebar.Menu>
			</Sidebar.GroupContent>
		</Sidebar.Group>
	</Sidebar.Content>
	<Sidebar.Footer>
		<UserMenu />
	</Sidebar.Footer>
	<Sidebar.Rail />
</Sidebar.Root>
