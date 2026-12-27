<p align="center">
  <img src="assets/readme/icon.png" alt="RustyText 图标" width="120" height="120">
</p>

<h1 align="center">RustyText</h1>

<p align="center"><b>Windows 原生划词工具栏 · 轻量 · 低内存</b></p>

<p align="center">
  <a href="https://github.com/121forget/RustyText/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/121forget/RustyText?style=flat-square&label=Release"></a>
  <a href="https://github.com/121forget/RustyText"><img alt="GitHub Stars" src="https://img.shields.io/github/stars/121forget/RustyText?style=flat-square&label=Stars&color=yellow"></a>
  <a href="https://github.com/121forget/RustyText/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/121forget/RustyText/total?style=flat-square&label=Downloads&color=brightgreen"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/License-GPL--3.0--or--later-red?style=flat-square"></a>
  <a href="https://www.rust-lang.org/"><img alt="Rust" src="https://img.shields.io/badge/Rust-1.85%2B-orange?style=flat-square&logo=rust&logoColor=white"></a>
  <a href="https://github.com/121forget/RustyText/releases"><img alt="Windows" src="https://img.shields.io/badge/Platform-Windows-blue?style=flat-square&logo=windows&logoColor=white"></a>
</p>

<p align="center"><b>简体中文</b> | <a href="README.en.md">English</a></p>

<p align="center"><a href="https://rustytext.pages.dev/">官网与动作库</a></p>

RustyText 是在 **TextGO** 基础上重写和扩展的 Windows 原生划词工具栏。划选文字后，可以快速翻译、搜索、转换文本或执行自定义动作。

## 亮点

- **原生轻量**：后台使用 Rust 与 Win32 实现托盘、划词监听和工具栏；设置页面按需打开，关闭后释放界面资源，日常后台运行无需持续启动 WebView2。当前 Windows 环境实测，关闭设置页面后后台内存占用约 **5 MB**，打开设置页面时约 **50 多 MB**。
- **识别与动作自由组合**：支持鼠标拖拽、双击、三击、Shift + 点击和自定义快捷键；每个快捷方式可以分别配置识别规则与执行动作。
- **丰富的内置能力**：文本转换与命名转换、正则表达式、脚本、网页搜索、LaTeX 转 OMML、AI 动作，以及可安装的第三方扩展。
- **全屏与场景处理**：进入全屏模式时自动暂停划词，退出后恢复，减少游戏、视频和演示场景中的误触发；同时处理锁屏、休眠等场景。
- **数据独立与安全**：与 TextGO 使用不同的应用标识、配置目录和安装目录，不覆盖原有程序或配置；API 密钥使用 Windows DPAPI 加密保存，配置导出默认不包含密钥。

## 近期版本更新

### v0.5.3

- **嵌套滚动修复**：修复设置页中「自定义列表」与「网页搜索浏览器下拉」滚动时外层设置页同时滚动的问题。新增基于可见滚动位置的滚轮边界仲裁：内层可滚动时独占滚轮，滚到顶/底后自动交接给外层设置页，既不会双容器同滚，也不会在边界卡住。
- **`rustytext://` 协议深链**：支持通过 `rustytext://open` 打开设置页，以及 `rustytext://install?url=...` 从动作库下载动作包；下载后仅进入设置页的导入预览，需用户核对并点击「应用到当前配置并保存」才会生效，不会自动改写配置。仅允许 HTTPS 下载地址（本机回环地址可使用 HTTP）。
- **发布流程**：新增 `Sync version tag` GitHub Actions 工作流，`main` 分支 `Cargo.toml` 版本号变更时自动创建同版本标签。

### v0.5.2

- **长按触发**：修复长按触发失效，长按不再走选区捕获，而是在指针位置直接弹出只含「粘贴」按钮的工具栏；新增「静默触发粘贴」开关，开启后长按直接发送 Ctrl+V 粘贴剪贴板内容，不弹出工具栏。
- **常规设置**：拆分为「运行与划词」「长按触发」「行为权限」「历史记录」「黑名单」多张卡片；脚本源码改为带行号的代码编辑器，并按 Python / Shell / PowerShell / JavaScript 启用语法高亮。
- **安装与卸载**：安装完成页新增「添加或合并预设规则 / 不再提示」二选一，仅在尚未处理过预设时出现；已有配置自动合并预设（按 id / 名称去重追加，保留现有设置与凭证），全新安装则直接应用，内置预设不含任何 API 凭证或自定义厂商；卸载程序新增可选的「同时删除用户配置与数据」。
- **导入提示**：移除旧版 TextGO 格式的兼容提示文案，无法识别的配置文件统一提示缺少 `schemaVersion`；旧版 `longPressSilentPaste` 设置项仍可兼容导入。

### v0.5.1

- **设置页打开时可继续划词**：设置窗口保持打开期间，切换到浏览器、编辑器等其他应用划选文字仍可正常弹出工具栏；在设置页自身控件内拖选不会误触发。此前打开设置页会暂停全部划词监听，且工具栏请求需等到设置页关闭后才能显示。

### v0.5.0

- **结果弹窗**：原文与输出均可直接编辑；原文显示在输出上方，默认单行，可点箭头或按 Ctrl+Enter 展开全部，左侧带强调色竖线；编辑原文后可点击「重新运行」按新内容重新执行当前动作，流式输出不会覆盖手动修改。翻译出结果后，底部目标语言选择器保持显示，切换语言即按当前原文重新翻译，其余结果页按钮保持不变。
- **动作组右键快捷执行**：工具栏左键点击动作组展开二级面板，右键直接执行组内第 1 个动作（不弹出右键菜单），二级面板中的动作组同样支持；动作组设置页补充相应提示。
- **标题栏主题切换**：标题栏最小化按钮左侧新增深色/浅色切换按钮（浅色显示太阳、深色显示月亮），点击立即切换并保存，同时同步托盘、工具栏与结果弹窗外观。
- **自定义列表**：分类模型、正则表达式、脚本、AI 对话、脚本执行、网页搜索 6 个列表的行首新增选中圆，行尾提供上移/下移与删除矢量图标；标题栏新增导入与「导出选中」按钮，可将选中项导出为可回导的配置 JSON；展开编辑面板不再重复显示删除按钮。

### v0.4.1

- **内置文本动作修正**：拆分单词、大小驼峰、下划线、短横线、常量、全大写、全小写、首字母大写等命名转换与原始 TextGO（es-toolkit）对齐——拆分单词保留 emoji，正确处理中英混排与非 ASCII 数字；首字母大写会将每个词的其余字母转为小写；去除变音符覆盖更多拉丁扩展字符与组合符号；HTML 反转义支持 `&#039;` 等零填充实体。
- **工具栏文案**：小驼峰动作在工具栏中的标题由「驼峰命名」改为「小驼峰命名」，与大驼峰命名区分更明确。

### v0.4.0

- **动作组**：规则动作可以选择「动作组」，自定义名称与图标，并在组内勾选多个动作。工具栏点击动作组后会在按钮位置展开二级面板（此时不收起工具栏），再次点击收起；也可以在「更多」中直接打开。
- **统一输出方式**：输出方式统一为跟随动作、复制、弹窗、弹窗 + 复制、直接替换、无输出 6 种。动作组作为容器不单独设置输出，组内每个动作独立配置输出方式；规则行与组内项目共用纯图标切换按钮，悬停可查看当前输出方式。
- **直接替换**：执行后自动切回来源窗口并将结果粘贴覆盖选区；粘贴失败时结果保留在剪贴板并给出提示。反转文本、文本裁剪、大小写与命名转换等内置文本处理动作默认使用直接替换。
- **网页搜索可指定浏览器**：支持 Chrome、Edge、Firefox、Opera，以及夸克、QQ 浏览器、360 安全、360 极速、搜狗高速、猎豹安全、2345 加速、傲游等国产浏览器，也可以填写自定义浏览器可执行文件路径；留空则使用系统默认浏览器。
- **安装向导**：安装完成页新增「立即启动 RustyText」选项。

### v0.3.0

- **扩展管理**：新增「扩展设置」，可以切换查看已安装与可安装扩展，支持查看详情、启用、禁用和卸载，也可以从本地 `.rtxext` 扩展包安装；覆盖升级会保留已安装扩展及其启停状态。
- **编辑器跳转扩展**：安装并启用后，划选 `main.rs:42` 或 `Program.cs:10:27` 之类的文本，可直接打开对应编辑器并跳到指定行或列，支持 VS Code、Notepad++ 等；默认在工具栏自动追加按钮，可在设置中关闭。
- **兼容性与体验改进**：改善与 Magic 视界社区版 Dock 的兼容性；新增系统托盘图标显示开关；修复双击 `rustytext.exe` 启动时短暂闪出控制台窗口的问题。

### v0.2.0

- 结果弹窗新增「插入」按钮，自动切回原窗口并粘贴。
- 外观设置支持上传应用图标、调整设置界面圆角；工具栏大小改为 60%–200% 连续滑块。
- 规则与提示词按钮图标支持自定义上传 SVG、PNG、ICO。
- 常规设置的黑名单支持从已安装应用中选择。
- 关于页界面优化；托盘悬浮仅显示 RustyText，右键菜单显示版本号。

## AI 功能

### 单向翻译

划词后选择目标语言即可翻译，无需提前预设固定语言。每次翻译都可以根据当前内容临时选择中文、英文、日文或其他目标语言。

### 双语互译

选择两种语言后，RustyText 会根据选中文字自动判断翻译方向。例如设置中文和英文后，中文内容翻译成英文，英文内容翻译成中文。

### 对话提问模式

围绕选中的文字、段落或代码进行提问，结果窗口支持流式显示和继续追问，适合解释代码、总结文章、分析错误、润色文本和讨论选中内容。

## 识别与动作

- **识别**：内置规则、正则表达式、分类模型、语言识别以及扩展提供的识别方式，按快捷方式启用。
- **动作**：文本转换、命名转换、LaTeX 转 OMML、打开链接与路径、脚本、网页搜索、AI 动作和扩展动作。
- **动作组**：一条识别可以对应一个动作组，组内放置多个常用动作，在工具栏中作为二级面板展开。
- **输出方式**：每个动作（及动作组内每个项目）都可以独立选择跟随动作、复制、弹窗、弹窗 + 复制、直接替换或无输出。
- **扩展**：扩展以独立包分发，可在扩展设置中安装、启用或卸载；提供编辑器行列跳转等可选能力。
- **极简工具栏**：支持只显示矢量图标的极简模式，并支持系统、浅色、深色主题。

## 安装

从 [Releases](https://github.com/121forget/RustyText/releases) 下载最新的 `RustyText-0.5.3-setup.exe` 运行安装。安装完成后可在最后一步直接启动 RustyText。

## 与 TextGO 的关系

RustyText 在 [C5H12O5/TextGO](https://github.com/C5H12O5/TextGO) 基础上重写和扩展，使用 Rust 与 Windows 原生组件重新实现后台监听、托盘和工具栏。感谢 TextGO 作者 Xylitol（C5H12O5）及项目贡献者提供的原始实现和设计。

RustyText 在此基础上加入了后台资源占用优化、全屏暂停划词、按需选择目标语言的单向翻译、双语互译、AI 对话提问模式，以及动作组、统一输出方式与直接替换、扩展管理等增强功能。

RustyText 与 TextGO 独立运行，使用独立的应用标识、配置目录、协议和安装目录，不覆盖 TextGO 的程序文件或用户配置。

## 构建

需要 Rust 1.85 以上、MSVC、Windows SDK 和 NSIS 3.11。

```powershell
cargo test --workspace
cargo build --release
.\scripts\build-installer.ps1
```

如 NSIS 安装在自定义目录，可通过 `-MakensisPath` 指定 `makensis.exe`。构建输出位于 `target/`。仓库不会包含构建产物、安装包、用户数据、TextGO 数据、凭据或密钥文件。

发布：推送到 `main` 且 `Cargo.toml` 中 `[workspace.package] version` 变化时，GitHub Actions 的 `Sync version tag` 工作流会自动创建同版本标签 `vX.Y.Z`（已存在时不移动），使 Release 标签与版本号保持同步。

## 许可

RustyText 延续 TextGO 的 `GPL-3.0-or-later` 许可证，完整条款见 [LICENSE](LICENSE)。上游版权归属及第三方素材许可见 [版权与许可声明](NOTICE.md)。
