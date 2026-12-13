# NeatLive

简洁、轻快的多平台直播聚合客户端，只支持 Windows。

在一个软件里看虎牙、斗鱼、哔哩哔哩、抖音、快手的直播。界面用 [Slint](https://slint.dev) 编写，播放用 [mpv](https://mpv.io)，程序本体用 Rust。

NeatLive 是开源项目 [Simple Live](https://github.com/xiaoyaocz/dart_simple_live)（Flutter 版）的 Windows 重写版：功能参照原版，界面重新设计。它是独立项目，和原版作者没有隶属关系。

## 下载与运行

- 系统：Windows 10 / 11，64 位
- 正式版是单个 `NeatLive.exe`，不用安装，双击运行。播放器组件 libmpv 打包在 exe 里，第一次运行时释放到 `%LOCALAPPDATA%\NeatLive\mpv\`
- 抖音、快手的扫码登录窗口要用系统的 WebView2。Windows 11 自带；Windows 10 一般也已经装好了。不用这两个平台的登录就不需要它
- 装了 Noto Sans SC 字体时界面用它显示，没装则用系统的微软雅黑

## 功能

- **浏览**：首页推荐、分区浏览、搜索主播或房间号，也可以直接粘贴直播间链接
- **播放**：切换清晰度和线路、硬件解码、只听声音、截图（存到“图片\NeatLive”）、全屏、键盘快捷键
- **弹幕**：字号、不透明度、显示区域、滚动速度、描边；按关键词（支持正则）或用户屏蔽
- **聊天栏**：短时间内多人刷的同一句话合成一行，显示“等 N 人”；鼠标停在聊天栏上会暂停滚动，下方提示有多少条新消息；醒目留言单独标出金额；你关注的主播发言带星标
- **同时观看**：最多 9 个直播间同屏
- **关注**：分组、开播提醒（系统通知）、观看历史
- **电视**：导入 m3u / txt 直播源。直播源由你自己提供，NeatLive 不附带任何直播源
- **账号**：哔哩哔哩、斗鱼、抖音、快手都可以扫码登录。抖音和快手在官方网页里登录，软件只读取登录后的 Cookie
- **备份与同步**：导出 / 导入文件；WebDAV，存到你自己的网盘；局域网同步，可以和手机上的原版 Simple Live 互传关注
- **其他**：深色 / 浅色 / 跟随系统主题，6 种强调色，关闭时可以最小化到托盘，定时关闭，只允许运行一个实例

## 隐私与数据

NeatLive 不使用任何第三方服务器，也没有统计或遥测。它只会连接：

- 各直播平台自己的网站和接口，用来取直播间、画面和弹幕
- 你自己填写的 WebDAV 地址（只接受 https），以及你导入的电视直播源
- 局域网同步打开时，同一网络里的设备

本机保存的数据：

| 位置 | 内容 |
| --- | --- |
| `%APPDATA%\NeatLive\data.json` | 设置、关注、分组、历史、屏蔽词。各平台的登录 Cookie、WebDAV 密码，以及电视直播源和频道的地址（可能带访问密钥），都用 Windows DPAPI 加密后保存，只有当前 Windows 用户能解开 |
| `%APPDATA%\NeatLive\logs\` | 调试日志，只在设置里打开“记录调试日志”后才写 |
| `%LOCALAPPDATA%\NeatLive\mpv\` | 释放出来的 libmpv |
| `图片\NeatLive\` | 截图 |

导出的备份文件、WebDAV 备份和局域网同步都只包含关注、历史和屏蔽词，不包含账号登录信息和密码。对方通过局域网发来的数据，要你在 NeatLive 里确认后才会导入。

卸载时删掉 exe 和上面几个文件夹即可。

## 构建

需要：

- Rust（stable）和 Visual Studio 的 C++ 生成工具
- `libmpv-2.dll`：不在仓库里，用 `tools/build-libmpv.sh` 在 MSYS2 里从源码编译（精简版，约 17 MB），放到 `third_party/mpv/`，见 [third_party/mpv/README.md](third_party/mpv/README.md)

```powershell
powershell -ExecutionPolicy Bypass -File tools\build-release.ps1
```

脚本就是 `cargo build --release -p neat-live`，另外用 rustc 的 `--remap-path-prefix` 把编译进程序的本机路径（含 Windows 用户名）换成中性名称，最后检查 exe 里不再有本机路径，并输出 SHA-256。

生成的程序在 `target\release\NeatLive.exe`，是单个文件：`libmpv-2.dll` 压缩后打包在 exe 里，运行时释放出来，核对 SHA-256 无误后才加载。调试版（`cargo build -p neat-live`）直接用 `third_party/mpv` 里的 DLL。

测试：

```powershell
cargo test -p neat-live -p live-core -p mpv-player
```

这些都是离线单元测试（解析样例数据、打包解包弹幕协议、签名算法、加密存储等），不联网。平台改没改接口，要实际打开直播间检查；播放、切线、全屏这些也要手动试。

## 目录

- `crates/live-core`：各平台的接口（直播间信息、取流、弹幕、搜索、分区），每个平台一个文件，在 `src/sites/`
- `crates/mpv-player`：libmpv 的封装（运行时加载 DLL，OpenGL 渲染到界面下层）
- `crates/app`：界面（`ui/*.slint`）和程序本体（`src/`）
- `vendor/i-slint-renderer-skia`：Slint 渲染器的副本，只改了画字的一个函数（`draw_glyph_run`），让小字号中文更清晰。升级 Slint 时需要把这处改动重新加上
- `third_party/mpv`：libmpv 的头文件和编译说明
- `tools/`：编译 libmpv 的脚本、生成第三方组件清单的脚本
- `design/`：应用图标的设计稿

## 签名脚本

各平台的接口要求请求带签名。NeatLive 的处理方式：

- 抖音接口的 `a_bogus`：用 Rust 实现（`crates/live-core/src/sites/douyin_sign.rs`），输出与原版脚本逐字节一致
- 抖音弹幕连接的签名：使用原版 Simple Live 附带的脚本 `crates/live-core/src/sites/js/douyin_webmssdk.js`，其中包含字节跳动的 webmssdk 组件（经过混淆），原样保留，由内嵌的 QuickJS 执行
- 斗鱼：签名脚本不在仓库里，打开直播间时从斗鱼服务器获取，由 QuickJS 执行

QuickJS 里执行的脚本不能联网，也不能读写文件。出处见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

## 来源与致谢

NeatLive 由 [xiaoyaocz/dart_simple_live](https://github.com/xiaoyaocz/dart_simple_live)（Simple Live，Copyright (C) 2023-2025 xiaoyaocz）改写而来，也参考了它的维护分支 [June6699/dart_simple_live](https://github.com/June6699/dart_simple_live)。各平台接口的实现是从原版的 Dart 代码翻译成 Rust 的。

原版参考和引用的项目，NeatLive 同样间接受益：

- [AllLive](https://github.com/xiaoyaocz/AllLive)
- [dart_tars_protocol](https://github.com/xiaoyaocz/dart_tars_protocol)、[TarsCloud/Tars](https://github.com/TarsCloud/Tars)
- [wbt5/real-url](https://github.com/wbt5/real-url)
- [lovelyyoshino/Bilibili-Live-API](https://github.com/lovelyyoshino/Bilibili-Live-API)
- [IsoaSFlus/danmaku](https://github.com/IsoaSFlus/danmaku)
- [BacooTang/huya-danmu](https://github.com/BacooTang/huya-danmu)
- [YunzhiYike/douyin-live](https://github.com/YunzhiYike/douyin-live)
- [5ime/Tiktok_Signature](https://github.com/5ime/Tiktok_Signature)
- [SlotSun/dart_simple_live](https://github.com/SlotSun/dart_simple_live)（斗鱼 Cookie 续期）
- [fancerest-png/dart_simple_live](https://github.com/fancerest-png/dart_simple_live)（斗鱼扫码登录）

用到的主要开源组件：[Slint](https://slint.dev)（在 GPL-3.0 下使用）、[Skia](https://skia.org)、[mpv / libmpv](https://mpv.io)、[FFmpeg](https://ffmpeg.org)、[QuickJS](https://bellard.org/quickjs/)、[wry](https://github.com/tauri-apps/wry)（WebView2）、[tokio](https://tokio.rs)、[reqwest](https://github.com/seanmonstar/reqwest)。完整清单见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

## 许可证

本项目自己的代码按 [GPL-3.0-or-later](LICENSE) 授权，与原版相同。编译出的 `NeatLive.exe` 包含只按 GPL-3.0 授权的 Slint 界面库，所以整个程序按 **GPL-3.0** 发行。

你可以自由使用、修改和再分发；分发修改后的版本时，也必须以 GPL-3.0 公开对应的全部源码。

- 第三方组件清单：[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)
- 许可证与版权声明原文：[THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt)，发布正式版时和 exe 一起提供
- 两份文件都由 `tools/third-party-notices.mjs` 生成，依赖有变化时重新运行

每个正式版对应仓库里的一个提交，在发布页注明。exe 里打包的 libmpv 由 `tools/build-libmpv.sh` 按脚本里固定的各库版本从源码编译，对应源码可以从各库的官方仓库按这些版本取得。

## 声明

NeatLive 通过各平台网页公开使用的接口获取数据，不绕过付费、会员或地区限制，也不提供下载或录制直播的功能。

本项目与虎牙、斗鱼、哔哩哔哩、抖音、快手等平台没有任何关系。直播内容的版权归各平台和主播所有；使用时请遵守各平台的服务条款。

软件按 GPL-3.0 提供，不附带任何担保。

如果本项目侵犯了您的合法权益，请通过本仓库的 Issues 联系，会及时处理。提交问题时请不要附上账号 Cookie、私人直播源或含敏感信息的日志。
