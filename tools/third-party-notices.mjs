// Regenerates THIRD_PARTY_NOTICES.md from Cargo's dependency data.
//   node tools/third-party-notices.mjs
// Lists every crate the Windows and Android builds of NeatLive link (normal
// dependencies only; build tools and test-only crates are left out), with its
// license.
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
// Each program with the platform it is built for.
const programs = [
  ["neat-live", "x86_64-pc-windows-msvc"],
  ["neat-live-android", "aarch64-linux-android"],
];
const pkgs = new Map();
const seen = new Set();
let workspace = new Set();
for (const [program, platform] of programs) {
  const meta = JSON.parse(
    execFileSync("cargo", ["metadata", "--format-version", "1", "--filter-platform", platform], {
      cwd: root,
      maxBuffer: 256 * 1024 * 1024,
    }).toString(),
  );
  for (const p of meta.packages) pkgs.set(p.id, p);
  workspace = new Set(meta.workspace_members);
  const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
  // Walked afresh for each platform: a crate pulls in other crates on each.
  const visited = new Set();
  const stack = [meta.resolve.nodes.find((n) => pkgs.get(n.id).name === program).id];
  while (stack.length) {
    const id = stack.pop();
    if (visited.has(id)) continue;
    visited.add(id);
    seen.add(id);
    for (const d of nodes.get(id).deps) {
      if (d.dep_kinds.some((k) => k.kind === null)) stack.push(d.pkg);
    }
  }
}

const crates = [...seen]
  .filter((id) => !workspace.has(id))
  .map((id) => pkgs.get(id))
  .sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));

const esc = (s) => String(s ?? "").replaceAll("|", "\\|");
const rows = crates.map((p) => {
  const name = p.repository ? `[${esc(p.name)}](${p.repository})` : esc(p.name);
  return `| ${name} | ${esc(p.version)} | ${esc(p.license || "未注明")} |`;
});

const text = `# 第三方组件与授权

NeatLive 自己的代码按 GPL-3.0-or-later 授权；因为包含只按 GPL-3.0 授权的 Slint，编译出的程序（电脑版和手机版）整体按 [GPL-3.0](LICENSE) 发行。它用到的第三方组件如下，各自的版权归原作者所有。许可证原文见 [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt)。

## 随程序一起分发的文件

| 组件 | 授权 | 说明 |
| --- | --- | --- |
| [mpv](https://github.com/mpv-player/mpv) v0.42.0（\`libmpv-2.dll\`） | GPL-2.0-or-later | 播放内核。由 \`tools/build-libmpv.sh\` 从源码编译，下面的库静态链接在这个 DLL 里。正式版把这个 DLL 压缩后打包在 NeatLive.exe 里，运行时释放出来加载 |
| [FFmpeg](https://ffmpeg.org) n9.1 | LGPL-2.1-or-later | 只启用直播需要的解码和解封装，未开启 GPL 选项 |
| [libplacebo](https://code.videolan.org/videolan/libplacebo) v7.387.0 | LGPL-2.1-or-later | 视频渲染 |
| [libass](https://github.com/libass/libass) 0.17.5 | ISC | 字幕渲染 |
| [FreeType](https://freetype.org) 2.15.0 | FreeType License（FTL） | 字体光栅化 |
| [HarfBuzz](https://github.com/harfbuzz/harfbuzz) 15.2.0 | MIT | 文字排版 |
| [FriBidi](https://github.com/fribidi/fribidi) 1.0.18 | LGPL-2.1-or-later | 双向文字 |
| [nv-codec-headers](https://github.com/FFmpeg/nv-codec-headers) | MIT | NVIDIA 硬件解码接口（只在电脑版） |
| GCC 运行库、mingw-w64 运行库 | GPL-3.0 附 GCC Runtime Library Exception；ZPL-2.1 等 | 编译器自带的运行库（只在电脑版） |

手机版的 \`libmpv.so\` 由 \`tools/build-libmpv-android.sh\` 用同样版本的 mpv、FFmpeg、libplacebo、libass、FreeType、HarfBuzz、FriBidi 编译，另外包含：

| 组件 | 授权 | 说明 |
| --- | --- | --- |
| FFmpeg（手机版） | LGPL-3.0-or-later | 为了和 mbedTLS 一起使用，按 LGPL 第 3 版编译（\`--enable-version3\`） |
| [Mbed TLS](https://github.com/Mbed-TLS/mbedtls) v3.6.5 | Apache-2.0 | HTTPS。Android 没有可供原生库直接使用的 TLS 库 |
| LLVM libc++ | Apache-2.0 WITH LLVM-exception | Android NDK 自带的 C++ 运行库，静态链接 |

## 编译进程序的脚本

| 文件 | 来源 | 说明 |
| --- | --- | --- |
| \`crates/live-core/src/sites/js/douyin_webmssdk.js\` | 取自 [dart_simple_live](https://github.com/xiaoyaocz/dart_simple_live) 的 \`simple_live_core/lib/src/scripts/douyin_sign.dart\`（GPL-3.0），内含字节跳动的 webmssdk 1.0.0.53 | 计算抖音弹幕连接的签名。经过混淆，原样保留 |

脚本在程序里由 [QuickJS](https://bellard.org/quickjs/)（经 rquickjs，MIT）执行。斗鱼的签名脚本不在仓库里：打开斗鱼直播间时从斗鱼服务器获取，同样交给 QuickJS 执行。

## 运行时使用、但不随程序分发

| 组件 | 说明 |
| --- | --- |
| Microsoft Edge WebView2 Runtime | 抖音、快手扫码登录窗口使用的系统组件，Windows 自带，NeatLive 不包含也不分发它 |

## 编译进程序的 Rust 库

下表由 \`tools/third-party-notices.mjs\` 根据 Cargo 依赖自动生成，共 ${crates.length} 个。其中 Slint（界面库）按 GPL-3.0 授权使用；\`vendor/i-slint-renderer-skia\` 是 Slint 渲染器的修改版，\`vendor/i-slint-backend-android-activity\` 是 Slint 安卓后端的修改版，同样按 GPL-3.0 发布。Skia 图形库经由 skia-safe / skia-bindings 编译进程序，Skia 本身以 BSD-3-Clause 授权。

| 库 | 版本 | 授权 |
| --- | --- | --- |
${rows.join("\n")}
`;

writeFileSync(join(root, "THIRD_PARTY_NOTICES.md"), text.replaceAll("\r\n", "\n"));
console.log(`THIRD_PARTY_NOTICES.md: ${crates.length} crates`);

// ---- THIRD_PARTY_LICENSES.txt: the license texts themselves, shipped with
// the release. Identical texts are printed once, with every component that
// uses them listed above.
const LICENSE_FILE = /^(licen[cs]e|copying|notice|copyright|unlicense)/i;
function licenseFiles(dir) {
  const out = [];
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    if (statSync(p).isFile() && LICENSE_FILE.test(name)) out.push(p);
    else if (statSync(p).isDirectory() && /^licenses$/i.test(name))
      for (const n of readdirSync(p)) if (statSync(join(p, n)).isFile()) out.push(join(p, n));
  }
  return out.sort();
}
const groups = new Map(); // text hash -> { text, users: [] }
const missing = [];
function add(user, files) {
  for (const file of files) {
    const text = readFileSync(file, "utf8").replaceAll("\r\n", "\n").trim();
    const key = createHash("sha256").update(text).digest("hex");
    if (!groups.has(key)) groups.set(key, { text, users: [] });
    groups.get(key).users.push(`${user} (${file.split(/[\\/]/).pop()})`);
  }
}
for (const p of crates) {
  const files = licenseFiles(dirname(p.manifest_path));
  if (files.length) add(`${p.name} ${p.version}`, files);
  else missing.push(`${p.name} ${p.version}: ${p.license || "未注明"}`);
}
// The libraries inside libmpv-2.dll, from the sources tools/build-libmpv.sh
// built it from, and the MinGW runtime it links. Set MPV_BUILD_ROOT / MSYS_PREFIX
// if they are elsewhere.
const mpvRoot = process.env.MPV_BUILD_ROOT || "D:/Build/mpvlite";
const msys = process.env.MSYS_PREFIX || "C:/msys64/ucrt64";
const native = [
  ["mpv", `${mpvRoot}/src/mpv`, ["Copyright", "LICENSE.GPL", "LICENSE.LGPL"]],
  ["FFmpeg", `${mpvRoot}/src/ffmpeg`, ["LICENSE.md", "COPYING.LGPLv2.1", "COPYING.LGPLv3"]],
  ["Mbed TLS (Android)", `${mpvRoot}/src/mbedtls`, ["LICENSE"]],
  ["libplacebo", `${mpvRoot}/src/libplacebo`, ["LICENSE"]],
  ["libass", `${mpvRoot}/src/libass`, ["COPYING"]],
  ["FriBidi", `${mpvRoot}/src/fribidi`, ["COPYING"]],
  ["HarfBuzz", `${mpvRoot}/src/harfbuzz`, ["COPYING"]],
  ["FreeType", `${mpvRoot}/src/freetype`, ["LICENSE.TXT", "docs/FTL.TXT"]],
  ["nv-codec-headers", `${msys}/share/licenses/ffnvcodec-headers`, ["LICENSE"]],
  ["GCC runtime", `${msys}/share/licenses/libgcc`, ["COPYING.RUNTIME", "COPYING3"]],
  ["mingw-w64 runtime", `${msys}/share/licenses/crt`, ["COPYING", "COPYING.MinGW-w64.txt", "COPYING.MinGW-w64-runtime.txt"]],
  ["winpthreads", `${msys}/share/licenses/libwinpthread`, ["COPYING"]],
];
// QuickJS ships inside the rquickjs-sys package, one folder down.
const qjs = crates.find((p) => p.name === "rquickjs-sys");
if (qjs) native.push(["QuickJS (in rquickjs-sys)", join(dirname(qjs.manifest_path), "quickjs"), ["LICENSE"]]);
// Texts kept in the repository for components whose packages lack them
// (Skia arrives as a prebuilt library through skia-bindings).
for (const n of readdirSync(join(root, "third_party", "licenses")))
  native.push([n.replace(/\.txt$/, ""), join(root, "third_party", "licenses"), [n]]);
const nativeMissing = [];
for (const [label, dir, names] of native) {
  const files = names.map((n) => join(dir, n));
  const have = files.filter((f) => existsSync(f));
  if (have.length) add(label, have);
  if (have.length < files.length) nativeMissing.push(`${label}: ${files.filter((f) => !existsSync(f)).map((f) => f.split(/[\\/]/).pop()).join(", ")}`);
}
const sep = "=".repeat(78);
let lic = `NeatLive 第三方组件许可证原文

NeatLive 本身按 GNU GPL 第 3 版发布（见 LICENSE）。下面是它包含的第三方组件的
许可证与版权声明原文，由 tools/third-party-notices.mjs 从各组件的发布包中收集。
相同的文本只列一次，上方注明使用它的组件。组件清单见 THIRD_PARTY_NOTICES.md。
`;
for (const g of [...groups.values()].sort((a, b) => b.users.length - a.users.length)) {
  lic += `\n${sep}\n${g.users.join("\n")}\n${sep}\n\n${g.text}\n`;
}
if (missing.length) {
  lic += `\n${sep}\n以下组件的发布包里没有附许可证文件，按其声明的授权使用：\n${sep}\n\n${missing.join("\n")}\n`;
}
writeFileSync(join(root, "THIRD_PARTY_LICENSES.txt"), lic);
console.log(`THIRD_PARTY_LICENSES.txt: ${groups.size} distinct texts, ${missing.length} crates without a license file`);
if (nativeMissing.length) console.log("native license files not found: " + nativeMissing.join("; "));
