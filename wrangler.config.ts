import { defineWranglerConfig } from "wrangler/experimental-config";

// Tooling-only config. `cf` delegates Rust Worker build/dev to Wrangler, which
// runs the custom Rust build before bundling `build/index.js` + Wasm.
export default defineWranglerConfig({
  build: {
    command: "worker-build --release",
    watchDir: "src",
  },
});
