<div align="center">

<img src="crates/app/assets/icon-256.png" width="112" alt="NeatLive 图标">

# NeatLive

**简洁、轻快的多平台直播聚合客户端 · Windows / Android**

在电脑和手机上看虎牙、斗鱼、哔哩哔哩、抖音、快手的直播和弹幕

![Windows 10 / 11](https://img.shields.io/badge/Windows-10%20%2F%2011-0078D4?style=flat-square)
![Android 8.0+](https://img.shields.io/badge/Android-8.0%2B-3DDC84?style=flat-square)
![Rust](https://img.shields.io/badge/Rust-Slint%20%2B%20libmpv-B7410E?style=flat-square)
![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-2E7D32?style=flat-square)
![No telemetry](https://img.shields.io/badge/遥测-无-555?style=flat-square)

[下载](#下载与运行) · [功能](#功能) · [隐私与数据](#隐私与数据) · [常见问题](#常见问题) · [从源码构建](#从源码构建) · [声明](#声明)

</div>

<br>

![NeatLive 首页](docs/images/home.png)

<table>
  <tr>
    <td width="50%"><img src="docs/images/room.png" alt="直播间与弹幕"></td>
    <td width="50%"><img src="docs/images/settings.png" alt="设置"></td>
  </tr>
  <tr>
    <td align="center">直播间：画面弹幕 + 聊天栏</td>
    <td align="center">设置：主题、强调色、窗口行为</td>
  </tr>
</table>

<sub>截图使用调试版的演示模式：直播间、主播、观众和弹幕都是虚构的，不涉及真实的主播和用户。画面取自 Blender 基金会的开源动画电影 <a href="https://durian.blender.org">Sintel</a>（© copyright Blender Foundation | durian.blender.org），按 <a href="https://creativecommons.org/licenses/by/3.0/">CC BY 3.0</a> 使用，截图时有裁剪。</sub>

> [!IMPORTANT]
> NeatLive 是**非官方的第三方客户端**，与各直播平台没有任何关系，也不是原版 Simple Live 的官方版本。它只播放平台公开提供的直播，**不能下载或录制直播**，**不绕过付费、会员或地区限制**。使用时请遵守各平台的服务条款。详见[声明](#声明)。

## 简介

NeatLive 是开源项目 [Simple Live](https://github.com/xiaoyaocz/dart_simple_live)（Flutter 版）的 Windows 和 Android 重写版：功能参照原版，界面重新设计，程序用 Rust 编写。它是独立项目，和原版作者没有隶属关系。

- **一个文件**：电脑版只有一个 `NeatLive.exe`，不用安装；手机版是一个 APK
- **轻快**：界面用 [Slint](https://slint.dev) 原生绘制，播放用 [mpv](https://mpv.io) 并开启硬件解码；界面不依赖浏览器内核
- **不收集数据**：没有统计、遥测或广告；除了各直播平台和你自己填写的地址，不连接任何服务器
- **可核对**：源码完整公开，每个正式版都注明对应的提交，并附 SHA-256

## 下载与运行

### Windows

在本仓库的 **Releases** 页面下载 `NeatLive.exe`，双击运行。

| 项目 | 说明 |
| --- | --- |
| 系统 | Windows 10 / 11，64 位 |
| 运行库 | 需要微软 Visual C++ 运行库（x64）。大多数电脑已经装过；如果打开时提示找不到 `VCRUNTIME140.dll` 或 `MSVCP140.dll`，从微软官方下载 [vc_redist.x64.exe](https://aka.ms/vs/17/release/vc_redist.x64.exe) 安装即可（说明见[微软文档](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist)） |
| 安装 | 不用安装。播放组件 libmpv 打包在 exe 里，第一次运行时释放到 `%LOCALAPPDATA%\NeatLive\mpv\` |
| WebView2 | 只有抖音、快手的登录窗口需要。Windows 11 自带，Windows 10 一般也已装好 |
| 字体 | 装了 Noto Sans SC 时界面用它显示，否则用系统的微软雅黑 |
| 校验 | 每个版本附有 `SHA256SUMS.txt`，可以用 `Get-FileHash NeatLive.exe` 核对 |

> [!NOTE]
> exe 没有购买代码签名证书，第一次运行时 Windows 可能提示“Windows 已保护你的电脑”，点 **更多信息 → 仍要运行** 即可。个别杀毒软件可能误报，原因是程序会释放内嵌的 DLL，并内置了脚本引擎。源码和构建方法都公开，你可以自己编译后核对。

### Android

在 **Releases** 页面下载 `NeatLive-<版本>.apk`，在手机上打开安装。没有上架应用商店，安装时系统会询问是否允许安装来自浏览器或文件管理器的应用，允许即可。

| 项目 | 说明 |
| --- | --- |
| 系统 | Android 8.0 及以上，64 位 ARM 手机（另含 x86_64，供模拟器使用） |
| 权限 | 只有网络、Wi-Fi 状态和局域网广播（用于局域网同步）；保存截图和二维码时写入相册，不读取相册 |
| 校验 | 安装包的签名证书 SHA-256 为 `1db8dc1d8cbbe2c64a974c77f6191be1c15cf914ebd5bd9f768b6078ee79cb48`，以后的版本都用同一个证书签名 |

## 功能

| | |
| --- | --- |
| **浏览** | 首页推荐、分区浏览、直接粘贴直播间链接；搜索分“直播间”和“主播”两栏，“主播”栏也能找到没开播的主播并直接关注 |
| **播放** | 切换清晰度和线路、硬件解码、只听声音、截图（存到“图片\NeatLive”）、全屏、键盘快捷键 |
| **弹幕** | 字号、不透明度、显示区域、滚动速度、描边；按关键词（支持正则）或用户屏蔽 |
| **聊天栏** | 短时间内多人刷的同一句话合成一行，显示“等 N 人”；鼠标停在聊天栏上暂停滚动，并提示有多少条新消息；醒目留言单独标出金额；你关注的主播发言带星标 |
| **同时观看** | 最多 9 个直播间同屏 |
| **关注** | 分组、开播提醒（Windows 系统通知）、观看历史 |
| **电视** | 导入 m3u / txt 直播源。直播源由你自己提供，NeatLive **不附带任何直播源** |
| **账号** | 可登录哔哩哔哩、斗鱼、抖音、快手。抖音、快手在官方网页里登录，软件只读取登录后的 Cookie |
| **备份与同步** | 导出 / 导入文件；WebDAV（存到你自己的网盘）；局域网同步，可以和手机上的原版 Simple Live 互传关注 |
| **其他** | 深色 / 浅色 / 跟随系统主题，6 种强调色，最小化到托盘，定时关闭，只运行一个实例 |

手机版目前有：首页推荐、分区、搜索；直播间的弹幕和聊天栏（同样合并刷屏、单独标出醒目留言）；清晰度、线路、硬件解码；横屏全屏里的截图、定时关闭、画面比例；离开应用时小窗继续播放；关注和分组、观看历史、屏蔽词、弹幕设置；四个平台的扫码登录和网页登录，并能校验登录是否仍然有效；和电脑版、原版 Simple Live 局域网同步。电视直播源、开播提醒、WebDAV 和备份文件、多画面目前只有电脑版有。

支持的平台：虎牙、斗鱼、哔哩哔哩、抖音、快手。平台随时可能修改接口，某个平台暂时打不开时，请在 Issues 反馈。

## 隐私与数据

NeatLive **不使用任何第三方服务器，没有统计或遥测**。它只会连接：

- 各直播平台自己的网站和接口，用来获取直播间信息、画面和弹幕
- 你自己填写的 WebDAV 地址（只接受 `https://`），以及你导入的电视直播源
- 打开局域网同步时，同一网络里的设备

数据只保存在本机：

| 位置 | 内容 |
| --- | --- |
| `%APPDATA%\NeatLive\data.json` | 设置、关注、分组、历史、屏蔽词。登录 Cookie、WebDAV 密码、电视直播源和频道地址（可能带访问密钥）都用 Windows DPAPI 加密，只有当前 Windows 用户能解开；加密失败时不会改存明文 |
| `%APPDATA%\NeatLive\logs\` | 调试日志，只在设置里打开“记录调试日志”后才写；网址参数、Cookie、令牌等写入前会被隐去 |
| `%LOCALAPPDATA%\NeatLive\mpv\` | 释放出来的 libmpv，每次加载前核对 SHA-256 |
| `图片\NeatLive\` | 截图 |

手机版的数据都在应用自己的私有目录里，其他应用读不到；登录 Cookie 用 Android Keystore 里的密钥加密，已关闭系统备份，卸载应用即全部删除。截图和保存的登录二维码存到相册的 `Pictures/NeatLive`。

备份文件、WebDAV 备份和局域网同步**只包含关注、分组、历史和屏蔽词**，不包含登录信息、密码和电视直播源。对方通过局域网发来的数据，要你在 NeatLive 里确认后才会导入。

> [!WARNING]
> 局域网同步和原版 Simple Live 一样使用未加密的 HTTP，同一网络里的其他设备可能看到传输的关注列表。请只在家里等可信的网络中使用。局域网同步在“设置 → 数据与同步”里手动打开，每次启动 NeatLive 时都是关闭的。

卸载：删除 exe 和上面几个文件夹即可，NeatLive 不写注册表启动项，也不安装服务。

## 常见问题

<details>
<summary><b>为什么抖音的弹幕要用一段 JavaScript？</b></summary>

抖音的弹幕连接要求带一个签名，这个签名由字节跳动网页里的 webmssdk 组件计算，算法经过混淆，无法可靠地改写成 Rust。NeatLive 和原版 Simple Live 一样，附带这段脚本（`crates/live-core/src/sites/js/douyin_webmssdk.js`），在内嵌的 QuickJS 里执行。这段脚本在 QuickJS 里不能联网，也不能读写文件。抖音接口的另一个签名 `a_bogus` 已用 Rust 实现。详见[签名脚本](#签名脚本)。

</details>

<details>
<summary><b>斗鱼的签名脚本从哪里来？</b></summary>

不在本仓库里。打开斗鱼直播间时，从斗鱼服务器获取该直播间的签名脚本，在 QuickJS 里执行，和原版做法相同。

</details>

<details>
<summary><b>和原版 Simple Live 能一起用吗？</b></summary>

可以。两者的数据各自独立，可以通过局域网同步或备份文件互传关注和历史。

注意：局域网同步和原版使用相同的端口（23234 / 23235），所以**同一台电脑上**不能让两者同时打开局域网同步；和手机上的 Simple Live 互传不受影响。

</details>

<details>
<summary><b>某个平台打不开了怎么办？</b></summary>

多半是平台修改了接口。请在 Issues 里写明平台、房间号和 NeatLive 版本；如果打开了调试日志，可以附上（提交前请自己看一遍）。

</details>

## 从源码构建

<details>
<summary>展开构建说明</summary>

需要：

- Rust（stable）和 Visual Studio 的 C++ 生成工具
- `libmpv-2.dll`：不在仓库里，用 `tools/build-libmpv.sh` 在 MSYS2 里从源码编译（精简版，约 17 MB），放到 `third_party/mpv/`。所用各库的确切版本见 [third_party/mpv/README.md](third_party/mpv/README.md)

构建正式版：

```powershell
powershell -ExecutionPolicy Bypass -File tools\build-release.ps1
```

脚本就是 `cargo build --release -p neat-live`，另外用 rustc 的 `--remap-path-prefix` 把编译进程序的本机路径（含 Windows 用户名）换成中性名称，最后检查 exe 里不再有本机路径，并输出 SHA-256。

生成的程序在 `target\release\NeatLive.exe`，是单个文件：`libmpv-2.dll` 压缩后打包在 exe 里，运行时释放出来，核对 SHA-256 无误后才加载。调试版（`cargo build -p neat-live`）直接用 `third_party/mpv` 里的 DLL。

演示模式（只在调试版里有）：设置环境变量 `SIMPLELIVE_DEMO` 为一个放有 `cover1.jpg`…`cover9.jpg`、`avatar1.png`…`avatar9.png` 的文件夹，各平台标签下显示的就都是虚构的直播间、主播和弹幕，视频默认播放开源电影 Sintel。README 里的截图就是这样拍的。

打包发布：`tools\package-release.ps1` 要求代码已全部提交，构建后在 `dist\` 生成 exe、带许可证的 zip、`SHA256SUMS.txt` 和发布说明。

构建安卓版：

```bash
tools/build-android.sh [x86_64|arm64|all]
```

需要 Android SDK、NDK 和 JDK（`ANDROID_HOME`、`ANDROID_NDK_ROOT`、`JAVA_HOME`），以及 `third_party/mpv-android/<ABI>/libmpv.so`：不在仓库里，用 `tools/build-libmpv-android.sh` 在 MSYS2 里编译。脚本同样替换掉本机路径，并在打包后检查安装包里不再有用户名和本机路径。设置 `NEATLIVE_KEYSTORE` 和 `NEATLIVE_KEYSTORE_PASS_FILE`（或 `NEATLIVE_KEYSTORE_PASS`）时用该密钥签名，否则用 Android 调试密钥。

测试：

```powershell
cargo test -p neat-live -p live-core -p mpv-player
```

这些都是离线单元测试（解析样例数据、打包解包弹幕协议、签名算法、加密存储、备份内容等），不联网。平台接口有没有变化，要实际打开直播间检查；播放、切线、全屏也要手动试。

</details>

<details>
<summary>项目结构</summary>

| 目录 | 内容 |
| --- | --- |
| `crates/live-core` | 各平台的接口：直播间信息、取流、弹幕、搜索、分区。每个平台一个文件，在 `src/sites/` |
| `crates/mpv-player` | libmpv 的封装：运行时加载 DLL，用 OpenGL 渲染到界面下层 |
| `crates/shared` | 两个版本共用的部分：关注、历史和设置的保存，加密，局域网同步，格式规则 |
| `crates/app` | 电脑版的界面（`ui/*.slint`）和程序本体（`src/`） |
| `crates/android-poc` | 手机版：界面（`ui/phone.slint`）、程序本体（`src/`）和安卓部分（`android/`） |
| `vendor/i-slint-backend-android-activity` | Slint 安卓后端的副本，加了触摸重采样，让高刷新率屏幕上的拖动均匀。升级 Slint 时要把这处改动重新加上 |
| `vendor/i-slint-renderer-skia` | Slint 渲染器的副本，只改了画字的一个函数（`draw_glyph_run`），让小字号中文更清晰。升级 Slint 时要把这处改动重新加上 |
| `third_party/mpv` | libmpv 的头文件、编译说明和源码版本；`third_party/mpv-android` 放手机版的 libmpv.so |
| `tools/` | 编译 libmpv、构建和打包正式版、生成第三方组件清单的脚本 |
| `design/` | 应用图标的设计稿 |

</details>

## 签名脚本

各平台的接口要求请求带签名。NeatLive 的处理方式：

| 用途 | 实现 |
| --- | --- |
| 抖音接口的 `a_bogus` | Rust 实现（`crates/live-core/src/sites/douyin_sign.rs`），输出与原版脚本逐字节一致 |
| 抖音弹幕连接的签名 | 使用原版 Simple Live 附带的脚本 `douyin_webmssdk.js`，其中包含字节跳动的 webmssdk 组件（经过混淆），原样保留，由内嵌的 QuickJS 执行 |
| 斗鱼取流签名 | 脚本不在仓库里，打开直播间时从斗鱼服务器获取，由 QuickJS 执行 |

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

README 截图中的画面来自开源动画电影 [Sintel](https://durian.blender.org)（© Blender Foundation，CC BY 3.0）。

用到的主要开源组件：[Slint](https://slint.dev)（在 GPL-3.0 下使用）、[Skia](https://skia.org)、[mpv / libmpv](https://mpv.io)、[FFmpeg](https://ffmpeg.org)、[QuickJS](https://bellard.org/quickjs/)、[wry](https://github.com/tauri-apps/wry)（WebView2）、[tokio](https://tokio.rs)、[reqwest](https://github.com/seanmonstar/reqwest)。完整清单见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

## 许可证

本项目自己的代码按 [GPL-3.0-or-later](LICENSE) 授权，与原版相同。编译出的电脑版和手机版都包含只按 GPL-3.0 授权的 Slint 界面库，所以整个程序按 **GPL-3.0** 发行。

你可以自由使用、修改和再分发；分发修改后的版本时，也必须按 GPL-3.0 公开对应的全部源码。

- 第三方组件清单：[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)
- 许可证与版权声明原文：[THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt)，电脑版的压缩包和手机版的安装包里也各附带一份
- 两份文件由 `tools/third-party-notices.mjs` 生成，依赖有变化时重新运行

每个正式版都在发布页注明对应的提交。exe 里打包的 libmpv 按 [third_party/mpv/README.md](third_party/mpv/README.md) 列出的各库版本和提交从源码编译，对应源码可以从各库的官方仓库取得。更新记录见 [CHANGELOG.md](CHANGELOG.md)。

## 声明

- NeatLive 是非官方的第三方客户端，与虎牙、斗鱼、哔哩哔哩、抖音、快手等平台没有任何关系，也未获得它们的授权或认可。各平台的名称和商标归其所有者。
- NeatLive 通过各平台网页公开使用的接口获取数据，只播放平台公开提供的直播；不绕过付费、会员或地区限制，不提供下载或录制直播的功能，不附带任何直播源。
- 直播内容的版权归各平台和主播所有。使用 NeatLive 时请遵守所在地法律和各平台的服务条款，因使用产生的后果由使用者自行承担。
- 软件按 GPL-3.0 “按原样”提供，不附带任何担保。
- 如果本项目侵犯了您的合法权益，请通过本仓库的 Issues 联系，会及时处理。提交问题时请不要附上账号 Cookie、私人直播源或含敏感信息的日志；安全问题请按 [SECURITY.md](SECURITY.md) 私下报告。

## Star 趋势

<a href="https://www.star-history.com/#Trovoy/NeatLive&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=trovoy/neatlive&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=trovoy/neatlive&type=Date" />
    <img alt="Star 趋势" src="https://api.star-history.com/svg?repos=trovoy/neatlive&type=Date" />
  </picture>
</a>
