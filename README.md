# ClipRelay

全媒体高速剪贴板中转与 AI 网页无损还原套件（**IDE 插件 + Rust 单文件 Windows 中转站 + Chrome/Firefox MV3 浏览器扩展**）。

只需通过**纯文本剪贴板**，即可将包含**代码、图片（PNG/JPG/WebP）、PDF、Office 文档及任意二进制文件**的整个项目目录树无损中转并还原注入到 **Gemini / AI Studio / ChatGPT / WorkBuddy** 等 AI 网页输入框中。

## 核心架构

```text
[VS Code / JetBrains 插件 / 资源管理器 / 截图]
        │  Ctrl+C / 右键复制完整归档 / 拖入文件夹
        ▼
[clip-relay.exe — Rust 双版本单文件中转站（共享 relay-core 核心）]
  • 主力版 clip-relay.exe：Rust + CPUI 0.4.3 纯 CPU 渲染（零 WebView2、零 GPU、极速冷启动与极低内存）
  • 备选版 clip-relay-webview.exe：Rust + Tauri v2 零框架前端（shadcn/ui Zinc 风格、无边框自定义标题栏）
  • 点 × 彻底退出不常驻后台，自动整理并清理 -wal/-shm 为单文件 relay.db
  • 单文件 SQLite WAL 数据库 (%APPDATA%\clip-relay\relay.db)，双版本无缝互通
  • 元数据与大 BLOB 物理分表 + SHA-256 去重 + Zstd 压缩
  • 实时持久化，关闭重开原样恢复；支持多条混装 & >6MB 自动分片
        │  ⚡ 一键复制为 CR-ARCHIVE-V1 纯文本信封
        ▼
[ClipRelay MV3 浏览器扩展 — Chrome / Edge / Brave / Firefox]
  • 零常驻按钮，内存无损解码 + SHA-256 校验 + 超大分片自动拼装
  • 双模式随时切换并记忆：
      1) 📦 完整目录树 .zip（100% 原始目录层级 + 全部文件类型）
      2) 📄 代码 .md + 🖼 图片/PDF 独立附件（多模态视觉模型推荐）
        ▼
[Gemini / AI Studio / ChatGPT / WorkBuddy (cn & ai)]
```

## 仓库目录

- `protocol/` — `CR-ARCHIVE-V1` 协议规范（[SPEC.md](protocol/SPEC.md)）、TypeScript 编解码与纯内存 ZIP 读写库、跨语言（Rust / TypeScript / Kotlin）黄金测试向量
- `relay-app/` — Rust Cargo Workspace：共享核心 `crates/relay-core` + CPUI 极致性能主力版 `crates/relay-cpui`（`clip-relay.exe`）+ Tauri v2 备选版 `crates/relay-tauri`（`clip-relay-webview.exe`）
- `browser-extension/` — Chrome / Edge / Brave / Firefox 一体化 MV3 浏览器扩展
- `ide-plugins/vscode/` — VS Code 插件（纯文本 Markdown 复制 + 完整含图/二进制归档复制 + 混合暂存栈）
- `ide-plugins/jetbrains/` — JetBrains 全系列 IDE 插件（IDEA / WebStorm / PyCharm / GoLand 等）

## 下载免构建成品

前往本仓库的 **Actions**（每次提交自动构建 `clip-relay-windows-all-in-one` 及各单组件包）或 **Releases** 页面直接下载，无需本地编译。

## 本地开发与全量测试

```bash
pnpm install
pnpm run test:all                  # 运行 TypeScript (协议/扩展/VS Code) + Rust 集成/性能/跨语言测试
pnpm run build:all -- --production # 构建 Chrome/Firefox 扩展与 VS Code 插件
cd ide-plugins/jetbrains && ./gradlew test buildPlugin
cargo build --manifest-path relay-app/Cargo.toml --release --bin clip-relay --bin clip-relay-webview
```
