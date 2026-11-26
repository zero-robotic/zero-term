# Kitty 图片协议（开发分支）

通过 APC `ESC _ G … ESC \\` 接收 Kitty 静态图片，使用现有 zui GPU 后端绘制。无需更换终端主协议或改变普通文字布局。

## 使用

在 zero-term 内运行：

```sh
python3 tools/kitty-image.py image.png --rows 10
```

`--rows` 保持宽高比，将显示高度设置为指定行数；`--snap-rows` 根据终端报告的像素尺寸自动取整行高。图片像素资源不因显示尺寸改变而重新解码。

## 已接入能力

- 直接传输 `t=d`，PNG、RGB、RGBA；分片 Base64，原始像素 zlib 解压。
- 查询、传输、传输并放置、复用放置、删除；图片 ID、图片编号、放置 ID。
- 源区域裁剪、行列尺寸、单元格内偏移、层级、光标移动控制。
- 每会话独立资源、滚动历史、滚动区域裁剪、备用屏幕、终端重置。
- 解码线程按需启动；解码不持有终端锁；已缓存资源重复绘制。
- 单图 64 MiB、总图片预留 128 MiB、最多 128 张图片及 4096 个放置、单边最大 8192 像素；这些是资源额度，不是进程峰值内存上限。

当前接入静态图片能力，不声明实现全部 Kitty 扩展。不支持文件/共享内存传输、动画、Unicode 占位符和相对放置。客户端应使用流式传输。图片保持网格坐标锚定，横向窗口 resize 时不会跟随相邻文字的软换行重新排布。尚未在 Windows/Linux 实机验证。

## 架构与依赖补丁

`vendor/vte` 基于 0.15.0，增加有界 APC 接收及默认空处理回调。`vendor/alacritty_terminal` 基于 0.26.0，增加可选图片观察者和网格生命周期通知。保留原有 PTY event loop、同步输出及解析顺序，避免另写一套字节流过滤器。两个依赖均保留原始许可证；Cargo 通过 `[patch.crates-io]` 使用本地副本。

`src/graphics.rs` 管理协议、资源与放置；`src/app.rs` 将图片按 z 层级加入现有场景。图片的物理像素尺寸与逻辑网格坐标通过 DPI 比例转换。

## 验证命令

```sh
cargo test --locked
cargo test --release --locked app::graphics_benchmarks -- --ignored --nocapture --test-threads=1
cargo test --release --locked app::benchmarks::performance_report -- --exact --ignored --nocapture --test-threads=1
```

GPU 测试需要桌面会话及真实 GPU 访问权限。`kitty_pty_visual` 经真实 PTY 输出图片并生成 `target/kitty/pty-gpu.ppm`，断言显示高度为 10 行。

性能数字和限制见 [性能记录](kitty-performance.md)。协议参考：[Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/)。
