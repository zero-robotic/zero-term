# Zero Term

基于 [zero-ui](https://github.com/zero-robotic/zero-ui) 的原生多 Tab 终端，使用 `alacritty_terminal 0.26` 处理终端协议、字符网格、滚动历史和 PTY。

## 运行

安装 Rust 1.95 或更新版本，然后执行：

```sh
cargo run --locked
```

zero-ui 固定到 GitHub 提交 `1fcc39669e1f51494169bfea3af10d7e6cf845a2`，无需旁边存在 zero-ui 源码目录。首次构建需要访问 GitHub 和 crates.io；如果 Cargo 的内置 Git 下载失败，可设置 `CARGO_NET_GIT_FETCH_WITH_CLI=true`。

macOS 可以生成应用包后双击启动：

```sh
./scripts/bundle-macos.sh
open "target/Zero Term.app"
```

应用包为本地开发构建，未签名、公证或安装到系统目录。

Windows 的 debug/release 可执行文件均使用 GUI 子系统，双击启动不会额外创建系统控制台窗口；应用内的 PTY 和 Shell 不受影响。目前双击启动时的标准输出与错误输出没有控制台可显示，文件日志迁移见下方待办。

## 待办

- [ ] 将应用诊断日志迁移到日志文件：覆盖启动失败、运行时错误与 panic，使用用户可写的日志目录，提供日志轮转及保留上限，并记录日志位置与排查方式。Windows 无控制台启动时也应保留诊断信息；不记录终端输入、密码或 Shell 正文。

## 功能

- 每个 Tab 独立运行默认 Shell，拥有自己的 PTY、屏幕、选区和 10,000 行滚动历史。
- Tab 显示当前前台进程的短名称（如 `zsh`、`vim`、`python3`），每 250ms 更新；超过 12 个字符时截短并加省略号。macOS/Linux 从 PTY 前台进程组读取，忽略 Shell 的 OSC 路径标题。
- 标签栏使用 zui `TabsView` 控件，布局、选中态和关闭交互由控件管理；终端会话独立持有，切换时不重建 Shell。
- 点击 `+` 新建 Tab，点击标签切换，点击 `×` 关闭。关闭最后一个 Tab 时退出窗口。
- Shell 退出后保留屏幕并标注 `done`，方便查看最后输出。
- 窗口尺寸变化同步到所有 Tab 的网格和 PTY。
- ANSI 16 色、256 色、真彩色、反色、下划线、删除线，Unicode 宽字符及组合字符。
- 鼠标拖动选区，系统剪贴板复制/粘贴，bracketed paste。
- 方向键、Ctrl/Alt 组合键、Home/End、PageUp/PageDown、Insert/Delete、F1–F12。
- 滚轮历史、备用屏幕、应用光标键，以及传统/SGR 鼠标事件。
- 输入法提交和预编辑显示，提供候选窗口光标位置。
- Kitty 静态图片流式传输、缓存与 GPU 绘制，可按整数行高显示；[支持范围与用法](docs/kitty-graphics.md)、[性能比较](docs/kitty-performance.md)。

| 操作 | macOS | 通用快捷键 |
| --- | --- | --- |
| 新建 Tab | Cmd+T | Ctrl+Shift+T |
| 关闭 Tab | Cmd+W | Ctrl+Shift+W |
| 下一个 / 上一个 Tab | Ctrl+Tab / Ctrl+Shift+Tab | 同左 |
| 选择第 1–9 个 Tab | Cmd+1…9 | Ctrl+Shift+1…9 |
| 复制选区 | Cmd+C | Ctrl+Shift+C |
| 粘贴 | Cmd+V | Ctrl+Shift+V |
| 滚动历史 | Shift+PageUp / PageDown | 同左 |

在启用鼠标协议的终端程序中，按住 Shift 可以使用本地文本选择和历史滚动。普通 Ctrl+C 仍发送中断到 Shell。

## 字体

点击标签栏右侧配置按钮，可用 `<` / `>` 选择通过等宽度量验证的已安装字体，用 `-` / `+` 调整终端字号（8–32）。方向键左右切换字体、上下调整字号；比例字体不能作为终端主字体。修改即时同步所有标签页，仅本次运行生效，界面字号不变。

自动查找 Menlo、DejaVu Sans Mono、Liberation Mono 或 Consolas。可指定字体文件：

```sh
ZERO_TERM_FONT=/path/to/monospace.ttf \
ZERO_TERM_FALLBACK_FONT=/path/to/cjk.ttc \
cargo run --locked
```

中文回退字体默认查找 Hiragino Sans GB、Noto Sans CJK 或微软雅黑。启用系统字体发现，并将已安装的 Nerd Font / Powerline 字体追加到回退列表，优先使用 Symbols Nerd Font Mono。字体从本机读取，不随项目分发。

Windows 上的 WSL 提示符图标由 Windows 端绘制：图标字体需要安装在 Windows 中，或用 `ZERO_TERM_SYMBOL_FONT` 指定可读取的字体文件。只在 WSL 内安装字体不会自动生效。例如在 PowerShell 中：

```powershell
$env:ZERO_TERM_SYMBOL_FONT = "D:\Fonts\SymbolsNerdFontMono-Regular.ttf"
cargo run --locked
```

该变量只添加图标回退，不改变主字体与终端网格尺寸。更换或安装字体后需重启应用。未安装或指定包含对应字形的字体时，仍可能显示缺字符号。

## 验证

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo run --locked -- --smoke-ms 1500
```

测试覆盖实际 Shell 输出与 PTY resize、键盘编码、安全边界内的粘贴编码、多 Tab 状态隔离和关闭、ANSI/中文选区及绘制场景校验。PTY 测试需要 `/bin/sh`，绘制测试需要上述字体之一。窗口 smoke test 需要图形桌面与运行登录 Shell 的权限。

已在 macOS 实际窗口验证新建、切换、关闭 Tab、命令粘贴执行、ANSI 颜色及中文显示。Linux/Windows 尚未进行运行验证；Windows 暂未接入前台进程名查询。

## 实现与边界

- `src/app.rs`：zero-ui `Application`、Tab 状态、输入路由、场景绘制。
- `src/terminal.rs`：Alacritty PTY 线程、事件队列、生命周期及尺寸同步。
- `src/input.rs`：按键/粘贴编码。
- `src/text.rs`：zero-ui Parley 字体与文本布局缓存。
- `src/palette.rs`：终端颜色映射。

使用 zero-ui GPU 渲染后端（wgpu）。UI 每 16ms 检查合并的终端更新标记，仅在内容、交互或光标状态改变时请求重绘。终端输出解析在 PTY 后台线程执行。

当前版本未实现分屏、会话持久化、搜索、标签重排和无障碍终端文本树。OSC 52 不接入系统剪贴板；复制/粘贴由用户快捷键触发。关闭 Tab 会结束该 Shell，终端历史不持久化。

## zui 接口升级评估（2026-11-18）

此次从 `c0402d4` 升级到远端默认分支 main 的 `c7ee7e1`。重新核查时，远端 master 仍是 2026-09-15 的 `8c75ac7`；旁边本地 zero-ui 工作目录属于另一套旧分支代码，不能代替远端 main。

| 接口变化 | 对业务编码的影响 | 本项目处理 |
| --- | --- | --- |
| 新增 `zui_app::clipboard::NativeClipboard`，实现 `zui_api::clipboard::Clipboard` | 更简单：连接初始化、持有、失败后的重试由适配器处理；业务只调用读写方法 | 删除直接 arboard 依赖及 Option/连接错误转换链；按需连接，保留原有粘贴大小行为（`usize::MAX`） |
| zui-app 默认 features 从 CPU 变为 GPU + CPU | 可按实际后端裁剪构建依赖 | 显式 `default-features = false`，仅开启 `gpu`、`clipboard`，运行时选择 `Backend::Gpu` |
| 新增 `reactive::ReactiveApplication`、状态作用域及类型化事件绑定 | 普通控件业务可少写刷新标记和消息路由；需要学习 Scope、观察依赖和绑定生命周期 | 终端仍以 Alacritty 网格为状态源，保留 Scene 级 Application，避免重复维护响应式状态 |
| `ViewApplication` 新增 `view_is_dirty`、`action`、`view_update`，支持 `ViewUpdate::Subtree` | 默认实现兼容旧代码；局部更新可减少整树重建，但手动选择子树须保证覆盖全部变化且 NodeId 有效 | 当前无 WidgetHost 控件树，不需要迁移 |
| `Application::animate_action` 可返回完整 WindowAction | 动画回调可请求重绘、退出和唤醒，能力增加；默认桥接旧 animate | 现有终端轮询和光标闪烁继续使用 update，无需新增调度层 |
| Scene/Painter、输入事件和文本布局调用兼容 | 本项目核心业务迁移成本低 | 保留终端协议、字形缓存、中文双列宽度、IME 和鼠标处理 |

结论：对本终端项目，业务代码小幅简化，构建配置稍有增加，核心终端复杂度不变。对表单、按钮等控件型业务，新响应式接口有望减少状态到视图的同步代码；局部刷新与任务能力也引入新的学习成本。本次没有把终端改写成响应式控件，因此不将这部分潜在收益当作已验证的结果。

后续升级到 `1fcc396`：上游将 winit 升级到 `0.31.0-beta.4`，用于修复混合 DPI 显示器之间拖动窗口的问题。此次 zui 的应用、输入和绘制公共接口保持兼容，终端业务逻辑无需调整，继续使用 GPU 后端。

后续升级到 `6fb572d`：上游统一字体资源，并在渲染前准备位图字形，修复 emoji 渲染崩溃问题。所有 zui 依赖固定到同一提交，终端业务代码无需调整。

终端网格使用主字体的固定前进宽度，中文占两列由 Alacritty 决定，不要求字形填满两列。所有文字使用同一请求字号，不按字符范围或字形宽度缩放。行高与公共基线根据同字号下的拉丁文、CJK 和组合字符布局度量计算。字形从单元格起点绘制，保留字体侧边留白与组合字符偏移；正文仅裁剪终端视口，光标反色重绘额外裁剪光标区域。字体回退链排除以点开头的内部界面字体，字体切换失败时保留原配置。

视觉回归：`cargo test render_typography_matrix -- --ignored --nocapture` 使用实际终端网格与 CPU/GPU 后端，在 `target/typography/` 生成 14/24 号字、1×/1.5×/2× 缩放的 PPM 图像及字体度量记录，包含中英混排、标点、组合字符、框线、选区、光标和同字号的普通 ZUI 文本参考。需要可用 GPU 和测试所用的 `/bin/sh`；字体采用本机默认字体及一个可用的替代等宽字体，跨机器比较时需使用相同字体文件。测试通过不代表视觉验收通过，需检查生成图像。


终端现在按 ANSI SGR 的粗体（1/22）、斜体（3/23）选择真实字体，包括粗斜体组合；光标反色重绘保留相同字形。布局缓存区分字重与斜体，切换字体或字号时一起失效，字重不改变终端列宽。缺少对应字形的字体回退到最近的真实字形，不进行重复描边或人为拉伸；例如只有常规字形的图标字体仍可正常显示。

普通文字默认字重 400，可用 `ZERO_TERM_FONT_WEIGHT=500 cargo run --locked` 请求更厚的字重（整数 1–1000，仅影响终端文字，不影响界面）。粗体请求至少 700。实际效果取决于字体提供的字重：Menlo 等静态字体可能将 500 匹配到常规体，要获得明显差异可请求 600/700 或选择提供 Medium 的等宽字体。非法值会报错。渲染器保留现有 hinting，不修改全局 gamma。

字重/斜体接口通过 `vendor/zui-text` 的小范围兼容补丁提供，基于同一固定上游提交；来源与移除条件见该目录 README。
