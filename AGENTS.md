# ClipRelay 项目开发与审查规范

## 核心工程纪律

1. **事实优先，不确定的事必须查证与谷歌搜索**：
   - 遇到任何不确定的外部库 API、框架行为（如 `cpui` / `cpui-desktop`、Win32 API、浏览器扩展 MV3、VS Code / JetBrains SDK）、版本特性或跨平台细节，**必须先查阅实际源码/文档或使用 Google 搜索核实**，绝不凭印象回答或盲目编码。
2. **每个已修 Bug 必须沉淀为自动化防复发测试**：
   - **以前修过的每一个 Bug，以及今后新修复的每一个 Bug，都必须配套至少一条自动化回归测试**（纳入 `cargo test --workspace`、`pnpm run test:ts` 或 JetBrains `./gradlew test` CI 门禁），用自动化测试而不是人工记忆杜绝复发。
3. **PR 审查与处置分级纪律**：
   - **有合并价值**：完成代码与 CI 审查后**不得擅自合并**，须先汇总改动要点、影响范围与审查结论向用户报告，**经用户明确确认后再执行合并**；
   - **有合并异议**：直接回复结构化修改意见（`REQUEST_CHANGES`）打回，要求作者按意见重新修改；
   - **没有合并价值**：说明清晰客观的理由后直接拒绝并关闭 PR。
4. **静态检查零警告门禁**：
   - 提交 Rust 变更前须通过 `pnpm run lint:rust`（即 `cargo clippy --manifest-path relay-app/Cargo.toml --workspace --all-targets -- -D warnings`），与 TypeScript 的 `pnpm run lint && pnpm run typecheck` 一同作为 CI 静态门禁。

## 架构红线

- **纯 Rust + CPUI 桌面端**：仅维护 `clip-relay.exe`（主中转站）与 `clip-relay-reader.exe`（只读伴侣），保持 `relay-ui-common` / `relay-cpui` / `relay-reader` 的 `cpui` 与 `cpui-desktop` 版本严格对齐，不引入 WebView/Tauri 残余。
- **零网络端口**：绝不监听任何 TCP/HTTP/WebSocket 端口；跨进程仅走每用户 SID + Windows SDDL 保护的 Overlapped 命名管道与 Chrome/Firefox Native Messaging。
- **只读短连接隔离**：`clip-relay-reader` 生产路径必须严格只读短连接访问 `relay.db`（`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`），兼容旧库结构且绝不执行写库。
- **低内存定位**：不引入无字节上限的常驻归档/脱敏副本缓存；窗口最小化/隐藏到托盘/切入小窗时及时释放归档缓存。
- **UI 视觉底线**：
  - 主软件使用 shadcn/ui Zinc 双主题，只读伴侣与浏览器扩展保持 macOS System Settings 低对比度柔和配色；
  - 所有悬停按钮背景与边框在浅色、深色模式下均须使用不透明实色且与父容器/行悬停背景保持清晰色差，杜绝悬停融色消失；
  - 桌面端禁用 `.popups_outside(true)`，所有 `.icon_only()` 按钮必须提供 `.tooltip(...)`；`ui.dialog` 若使用内层 `ui.scroll().fill()`（用于固定 Header/Footer、仅主体滚动），外层必须通过 `.panel(|s| s.h(...).max_h(...).p(0).gap(0))` 显式定高并配合三段式 `ui.column().w_fill().h_fill().gap(0)`，禁止在未定高的自适应 `ui.dialog` 内裸嵌 `ui.scroll()`（避免双滚动条）。
