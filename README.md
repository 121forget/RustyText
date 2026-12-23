# RustyText
<img width="1579" height="982" alt="image" src="https://github.com/user-attachments/assets/57506a31-1d41-416d-b836-3eee60863f6c" />

RustyText 是在 **TextGO** 基础上重写和扩展的 Windows 原生划词工具栏，保留划词后执行翻译、搜索、文本处理和自定义动作的工作流。

## 亮点

- 后台使用 Rust 和 Win32 实现托盘、划词监听和工具栏。
- 设置页面按需打开，关闭后释放界面资源。日常后台运行无需持续启动 WebView2。
- 当前 Windows 环境实测中，关闭设置页面后后台内存占用约 **5 MB**，打开设置页面时约 **50 多 MB**。
- 进入全屏模式时可以自动暂停划词，退出全屏后自动恢复，减少游戏、视频和演示场景中的误触发。
- 配置、历史记录和凭据使用独立目录，不覆盖 TextGO 的原有文件和设置。
- API 密钥使用 Windows DPAPI 加密保存。
- 新增拓展设置，可选择性安装或自行制作超出现有识别和动作设计框架的功能。现有拓展：编辑器行列跳转

## AI 功能

### 单向翻译

划词后选择目标语言即可翻译，无需提前预设固定语言。每次翻译都可以根据当前内容临时选择中文、英文、日文或其他目标语言。

### 双语互译

选择两种语言后，RustyText 会根据选中文字自动判断翻译方向。例如设置中文和英文后，中文内容翻译成英文，英文内容翻译成中文。

### 对话提问模式

围绕选中的文字、段落或代码进行提问，结果窗口支持流式显示和继续追问，适合解释代码、总结文章、分析错误、润色文本和讨论选中内容。

## 其他功能

- 自定义鼠标拖拽、双击、三击和键盘快捷键。
- 为每个快捷方式分别配置识别规则和执行动作。
- 支持文本转换、正则表达式、脚本、网页搜索和 AI 动作。
- 支持系统、浅色和深色主题。
- 工具栏极简模式，可以选择工具栏只显示矢量图形
- 支持全屏、锁屏和休眠场景处理。

## 与 TextGO 的关系

RustyText 在 [C5H12O5/TextGO](https://github.com/C5H12O5/TextGO) 基础上重写和扩展，使用 Rust 与 Windows 原生组件重新实现后台监听、托盘和工具栏。感谢 TextGO 作者 Xylitol（C5H12O5）及项目贡献者提供的原始实现和设计。

RustyText 在此基础上加入了后台资源占用优化、全屏暂停划词、按需选择目标语言的单向翻译、双语互译和 AI 对话提问模式。

RustyText 与 TextGO 独立运行，使用独立的应用标识、配置目录、协议和安装目录，不覆盖 TextGO 的程序文件或用户配置。

## 构建

需要 Rust 1.85 以上、MSVC、Windows SDK 和 NSIS 3.11。

```powershell
cargo test --workspace
cargo build --release
.\scripts\build-installer.ps1
```

如 NSIS 安装在自定义目录，可通过 `-MakensisPath` 指定 `makensis.exe`。构建输出位于 `target/`。仓库不会包含构建产物、安装包、用户数据、TextGO 数据、凭据或密钥文件。

## 许可

RustyText 延续 TextGO 的 `GPL-3.0-or-later` 许可证，完整条款见 [LICENSE](LICENSE)。上游版权归属及第三方素材许可见 [版权与许可声明](NOTICE.md)。
