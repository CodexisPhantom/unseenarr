import { defineConfig } from '@playwright/test';

// End-to-end tests run against the Vite dev server. Tests stub the API at
// the network layer (page.route), so no Rust binary has to run beside them;
// a full run against the real binary stays a manual smoke test
// (docs/12-testing.md).
export default defineConfig({
	testDir: './e2e',
	// The Vite dev server compiles routes on first hit, and machines
	// running several suites at once are slower than the 5s default.
	expect: { timeout: 10_000 },
	use: { baseURL: 'http://localhost:5173' },
	webServer: {
		command: 'bun run dev',
		url: 'http://localhost:5173/login',
		reuseExistingServer: !process.env.CI,
		timeout: 120_000
	}
});
