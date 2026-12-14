# Packs a NeatLive release into dist\:
#   NeatLive.exe                              the program itself
#   NeatLive-v<ver>-windows-x64.zip           exe + LICENSE + THIRD_PARTY_LICENSES.txt
#   SHA256SUMS.txt                            hashes of the two files above
#   release-notes.md                          text for the GitHub release page
#
#   powershell -ExecutionPolicy Bypass -File tools\package-release.ps1 [-SkipBuild] [-AllowDirty]
#
# A release must match a commit: the working tree has to be clean (no
# uncommitted changes) unless -AllowDirty is given for a trial run.
param([switch]$SkipBuild, [switch]$AllowDirty)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..").Path
Push-Location $root
try {
    $dirty = git status --porcelain
    if ($dirty -and -not $AllowDirty) { throw "Uncommitted changes; commit first (or pass -AllowDirty for a trial run).`n$($dirty -join "`n")" }
    $commit = (git rev-parse HEAD).Trim()
    $version = ([regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version\s*=\s*"([^"]+)"')).Groups[1].Value
    if (-not $version) { throw "No version in Cargo.toml" }
    $tag = "v$version"
    # https://github.com/<owner>/<repo>, for links on the release page.
    $remote = if ((git remote) -contains "origin") { git remote get-url origin } else { "" }
    $repoUrl = $remote -replace "\.git$", "" -replace "^git@github\.com:", "https://github.com/"
    $mpvSources = if ($repoUrl) { "$repoUrl/blob/$tag/third_party/mpv/README.md#source-versions" } else { "third_party/mpv/README.md" }

    if (-not $SkipBuild) {
        & powershell -ExecutionPolicy Bypass -File "$PSScriptRoot\build-release.ps1"
        if ($LASTEXITCODE) { exit $LASTEXITCODE }
    }
    $exe = Join-Path $root "target\release\NeatLive.exe"
    if (-not (Test-Path $exe)) { throw "No $exe; run without -SkipBuild" }

    $dist = Join-Path $root "dist"
    if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
    $stage = New-Item -ItemType Directory (Join-Path $dist "NeatLive-$tag")
    Copy-Item $exe, LICENSE, THIRD_PARTY_LICENSES.txt $stage
    Copy-Item $exe $dist
    $zipName = "NeatLive-$tag-windows-x64.zip"
    $zip = Join-Path $dist $zipName
    Compress-Archive -Path "$stage\*" -DestinationPath $zip
    Remove-Item $stage -Recurse

    $sums = foreach ($f in @("NeatLive.exe", $zipName)) {
        "$((Get-FileHash (Join-Path $dist $f) -Algorithm SHA256).Hash.ToLower())  $f"
    }
    # LF line endings, the format sha256sum reads.
    [IO.File]::WriteAllText((Join-Path $dist "SHA256SUMS.txt"), ($sums -join "`n") + "`n")

    # This version's section of CHANGELOG.md, without its heading.
    $log = Get-Content CHANGELOG.md -Raw -Encoding UTF8
    $m = [regex]::Match($log, "(?ms)^## \[$([regex]::Escape($version))\][^\n]*\n(.*?)(?=^## |^\[|\z)")
    $changes = if ($m.Success) { $m.Groups[1].Value.Trim() } else { "（CHANGELOG.md 里没有 $version 的记录）" }
    $exeSum = ($sums[0] -split ' ')[0]
    $zipSum = ($sums[1] -split ' ')[0]
    $notes = @"
$changes

## 下载

- ``NeatLive.exe``：单文件，双击运行
- ``$zipName``：同一个 exe，附带许可证文本

系统要求 Windows 10 / 11 64 位，并需要微软 Visual C++ 运行库（x64）。大多数电脑已经装过；如果打开时提示找不到 ``VCRUNTIME140.dll`` 或 ``MSVCP140.dll``，请从微软官方下载 [vc_redist.x64.exe](https://aka.ms/vs/17/release/vc_redist.x64.exe) 安装。

exe 没有数字签名，第一次运行时 Windows 可能提示“已保护你的电脑”，点“更多信息 → 仍要运行”。

| 文件 | SHA-256 |
| --- | --- |
| NeatLive.exe | ``$exeSum`` |
| $zipName | ``$zipSum`` |

## 源码

- 本版本对应提交 ``$commit``（标签 ``$tag``），用 ``tools\build-release.ps1`` 构建
- 内嵌的 libmpv 由 ``tools/build-libmpv.sh`` 编译，mpv、FFmpeg 等各库的确切源码版本见 [third_party/mpv/README.md]($mpvSources)
- 第三方许可证见压缩包里的 ``THIRD_PARTY_LICENSES.txt``

NeatLive 按 GPL-3.0 发布，不附带任何担保。
"@
    [IO.File]::WriteAllText((Join-Path $dist "release-notes.md"), $notes, (New-Object Text.UTF8Encoding $false))

    "Release $tag from $commit$(if ($dirty) { ' (DIRTY - trial only)' })"
    Get-ChildItem $dist | ForEach-Object { "  {0,-40} {1,12:N0} bytes" -f $_.Name, $_.Length }
} finally { Pop-Location }
