<script lang="ts">
	import { QueryClientProvider } from '@tanstack/svelte-query';
	import type { QueryClient } from '@tanstack/svelte-query';
	import AppSidebar from '#lib/components/app-sidebar.svelte';
	import * as Sidebar from '#lib/components/ui/sidebar/index.js';

	let { client }: { client: QueryClient } = $props();
</script>

<QueryClientProvider {client}>
	<Sidebar.Provider>
		<AppSidebar />
	</Sidebar.Provider>
</QueryClientProvider>
