# ClipRelay for JetBrains IDEs (IntelliJ IDEA & WebStorm)

适用于 JetBrains 全系列 IDE（**IntelliJ IDEA**、**WebStorm**、**PyCharm**、**GoLand**、**CLion**、**PhpStorm**、**Android Studio** 等）的全媒体无损归档与代码复制插件。

100% 对标 VS Code 版本，支持以 **`CR-ARCHIVE-V1`** 协议一键复制完整目录树归档（含代码、图片、PDF 及任意二进制文件）送入 ClipRelay 中转站或 AI 网页，同时保留传统 Markdown 代码块与代码暂存栈能力。

---

## ✨ 功能特性

- **完整目录树归档复制（`Alt+Shift+A`）**：
  - 一键将选中的文件夹、多文件或暂存栈打包为无损 `CR-ARCHIVE-V1` 归档信封复制到剪贴板，在 ClipRelay 桌面端或浏览器扩展中还原完整目录层级。
- **多处右键直达**：
  - **项目侧边栏（Project View）**：支持单选/多选文件与文件夹递归复制。
  - **编辑器标签页（Editor Tab）**与**代码编辑区（Editor Context）**：右键即用，最短操作路径。
- **所见即所得（Dirty Document First）**：
  - 优先读取当前编辑器尚未保存（`Ctrl+S`）的最新修改内容，避免复制磁盘旧代码；超大预览文件自动回退读取磁盘完整内容。
- **级联 `.gitignore` 过滤与暂存栈**：
  - 自动遵循项目根与子目录 `.gitignore` 规则，默认排除 `.git`、`node_modules`、`target`、`dist`、`build`、`.idea` 等目录。
- **完整多语言支持（i18n）**：
  - 动作、菜单及通知气泡自动跟随 IDE 语言（简体中文 / 英文）。

---

## 🚀 安装方法

1. 从 GitHub Releases 下载 `clip-relay-jetbrains-1.2.2.zip`（或全家桶包内 `jetbrains\*.zip`）。
2. 打开 **IntelliJ IDEA / WebStorm / PyCharm** 等 JetBrains IDE。
3. 打开 **Settings / Preferences** → **Plugins** → 右上角 ⚙️ → **Install Plugin from Disk...**。
4. 选择 `clip-relay-jetbrains-1.2.2.zip` 并确认安装。

---

## 🛠️ 构建与测试

在 `ide-plugins/jetbrains` 目录下执行：

```bash
# 运行单元测试
./gradlew test

# 打包插件（产物位于 build/distributions/clip-relay-jetbrains-1.2.2.zip）
./gradlew buildPlugin
```
