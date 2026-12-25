<script lang="ts">
	import { QueryClientProvider } from '@tanstack/svelte-query';
	import type { QueryClient } from '@tanstack/svelte-query';
	import * as Sidebar from '#lib/components/ui/sidebar/index.js';
	import UserMenu from '#lib/components/user-menu.svelte';

	let { client }: { client: QueryClient } = $props();
</script>

<QueryClientProvider {client}>
	<Sidebar.Provider>
		<UserMenu />
	</Sidebar.Provider>
</QueryClientProvider>
