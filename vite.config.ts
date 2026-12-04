import { defineConfig } from "vitest/config";
import vue from "@vitejs/plugin-vue";
import { resolve } from "path";
import { windowChunkBoundary } from './build/windowChunkBoundary';

// https://vitejs.dev/config/
export default defineConfig({
  plugins: [vue(), windowChunkBoundary()],
  resolve: {
    alias: {
      "@": resolve(__dirname, "src"),
    },
  },
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
	watch: {
		// Rust 侧由 tauri dev 的 cargo watch 负责，Vite 无需 watch src-tauri；
		// .tmpdir 是编辑工具的原子写临时目录，Windows 上被 watch 会 EBUSY 击垮 watcher。
		ignored: ['**/src-tauri/**', '**/.*.tmpdir/**'],
	},
  },
  envPrefix: ["VITE_", "TAURI_"],
  // Live2D/Pixi 按动态 import 边界自动分包，禁止把共享 helper 和有 SDK
  // 顶层检查的插件强制合包，否则普通窗口也会执行 Cubism runtime guard。
  // marked/dompurify/hljs 已由 core/markdownRenderer.ts 动态 import，自动形成独立 async chunk。
  build: {
    rollupOptions: {
      input: {
        main: resolve(__dirname, 'index.html'),
        splash: resolve(__dirname, 'splash.html'),
      },
      output: {
        manualChunks(id) {
          if (id.includes('node_modules')) {
            if (id.includes('@xterm')) return 'xterm-vendor'
          }
        },
      },
    },
  },
  test: {
    environment: "jsdom",
    globals: false,
    setupFiles: ["./tests/setup.ts"],
    // vitest 必须内联（2026-09-22 修复，勿删）：本项目根下 `vitest` 会被 Vite 判为外部
    // 依赖走原生 import，而 runner 状态在 Vite 处理的那份实例里 → 两份模块实例 →
    // 测试文件的 describe/beforeEach 拿不到 runner，报 "Vitest failed to find the runner"，
    // 表现为**全部文件失败且 0 用例运行**。与 vitest 版本无关（3.2.7/4.1.9/4.1.11/5.0.1 全中招）。
    server: { deps: { inline: ['vitest'] } },
    // scripts/*.test.mjs 是 node:test 专用 DB 测试（npm run test:db），
    // 不归 vitest；显式排除（保留 vitest 默认 exclude 全集）。
    exclude: [
      "**/node_modules/**",
      "**/dist/**",
      "**/cypress/**",
      "**/.{idea,git,cache,output,temp}/**",
      "scripts/**",
      // .claude/worktrees/ 是 git worktree 独立检出，内含同名测试副本。
      // 实测：不排除时收集 134 文件（其中 69 个来自 worktree），@/ 别名解析到主树 src
      // 而相对路径解析到 worktree mocks → 整文件失败 + 收集耗时翻倍；排除后 65 文件全过。
      ".claude/**",
      // evals/ 是付费 LLM eval（需要 ANTHROPIC_API_KEY + 真实模型调用），
      // 由专用配置单独跑（evals/delivery-trust/vitest.config.ts），绝不进 npm test。
      "evals/**",
    ],
    coverage: {
      provider: "v8",
      reporter: ["text", "lcov", "html"],
      reportsDirectory: "./coverage",
      include: ["src/**/*.ts"],
      exclude: [
        "src/**/__tests__/**",
        "src/types/**",
        "node_modules/**",
      ],
    },
  },
});