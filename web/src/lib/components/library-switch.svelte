<script lang="ts">
	import { resolve } from '$app/paths';
	import { Button } from '#lib/components/ui/button/index.js';

	let { current }: { current: 'movies' | 'shows' } = $props();
</script>

<div class="flex gap-1" role="group" aria-label="Library type">
	<Button
		size="sm"
		href={resolve('library')}
		variant={current === 'movies' ? 'default' : 'outline'}
		aria-current={current === 'movies' ? 'page' : undefined}
	>
		Movies
	</Button>
	<Button
		size="sm"
		href={resolve('shows')}
		variant={current === 'shows' ? 'default' : 'outline'}
		aria-current={current === 'shows' ? 'page' : undefined}
	>
		TV shows
	</Button>
</div>
