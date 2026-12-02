import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

export default defineConfig({
	plugins: [
		cloudflareTest({
			wrangler: { configPath: "./wrangler.jsonc" },
			miniflare: { bindings: { SOL_TOKEN: "test-token-0123456789", VERSIONS_KEPT: 2, BACKUPS_KEPT: 2 } },
		}),
	],
});
