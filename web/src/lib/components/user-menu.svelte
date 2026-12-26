<script lang="ts">
	import KeyIcon from '@lucide/svelte/icons/key-round';
	import ChevronsUpDownIcon from '@lucide/svelte/icons/chevrons-up-down';
	import LogOutIcon from '@lucide/svelte/icons/log-out';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { authClient } from '#lib/auth-client.js';
	import * as DropdownMenu from '#lib/components/ui/dropdown-menu/index.js';
	import * as Sidebar from '#lib/components/ui/sidebar/index.js';
	import { events } from '#lib/events.svelte.js';
	import { session } from '#lib/session.svelte.js';

	const sidebar = Sidebar.useSidebar();
	const queryClient = useQueryClient();
	let failure = $state('');

	async function signOut() {
		failure = '';
		try {
			const { error } = await authClient.signOut();
			if (error) {
				failure = error.message || 'Sign out failed. Try again.';
				return;
			}
		} catch {
			failure = 'Sign out failed. Check your connection and try again.';
			return;
		}
		events.disconnect();
		queryClient.clear();
		session.me = null;
		await goto(resolve('login'), { invalidateAll: true });
	}
</script>

{#if session.me}
	{#if failure}
		<p role="alert" class="px-2 pb-1 text-sm text-destructive">{failure}</p>
	{/if}
	<Sidebar.Menu>
		<Sidebar.MenuItem>
			<DropdownMenu.Root>
				<DropdownMenu.Trigger>
					{#snippet child({ props })}
						<Sidebar.MenuButton size="lg" {...props}>
							<span
								class="flex aspect-square size-8 items-center justify-center rounded-lg bg-sidebar-primary font-heading font-semibold text-sidebar-primary-foreground uppercase"
							>
								{session.me?.user.name.charAt(0)}
							</span>
							<span class="grid flex-1 text-start text-sm leading-tight">
								<span class="truncate font-medium">{session.me?.user.name}</span>
								<span class="truncate text-xs text-muted-foreground">
									{session.me?.user.email}
								</span>
							</span>
							<ChevronsUpDownIcon class="ms-auto size-4" />
						</Sidebar.MenuButton>
					{/snippet}
				</DropdownMenu.Trigger>
				<DropdownMenu.Content side={sidebar.isMobile ? 'bottom' : 'right'} align="end">
					<DropdownMenu.Item onclick={() => goto(resolve('api-keys'))}>
						<KeyIcon />
						API keys
					</DropdownMenu.Item>
					<DropdownMenu.Item onclick={signOut}>
						<LogOutIcon />
						Sign out
					</DropdownMenu.Item>
				</DropdownMenu.Content>
			</DropdownMenu.Root>
		</Sidebar.MenuItem>
	</Sidebar.Menu>
{/if}
