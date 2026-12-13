# Builds the release NeatLive.exe (a single file; libmpv is packed inside).
#   powershell -ExecutionPolicy Bypass -File tools\build-release.ps1 [-TargetDir <dir>]
#
# Paths compiled into the executable (for panic messages) would otherwise
# include this computer's folders, and with them the Windows user name:
# rustc's --remap-path-prefix rewrites them to neutral names. Both slash
# forms are mapped, since either can end up in a path.
param([string]$TargetDir = "")
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..").Path
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE ".rustup" }
$maps = @(
    @($cargoHome, "/cargo"),
    @($rustupHome, "/rustup"),
    @($root, "/neatlive")
)
if ($TargetDir) { $maps += , @((New-Item -ItemType Directory -Force $TargetDir).FullName, "/target") }
$flags = foreach ($m in $maps) {
    $from = $m[0].TrimEnd('\', '/')
    "--remap-path-prefix=$from=$($m[1])"
    "--remap-path-prefix=$($from.Replace('\', '/'))=$($m[1])"
}
$env:RUSTFLAGS = ($flags -join [char]0x1f)
# CARGO_ENCODED_RUSTFLAGS keeps paths with spaces intact (0x1F separated).
$env:CARGO_ENCODED_RUSTFLAGS = $env:RUSTFLAGS
Remove-Item Env:RUSTFLAGS
# C code built by the cc crate (QuickJS) records its source path in assert
# messages; MSVC's /d1trimfile strips the given prefix from those paths. It goes
# in CL, which cl.exe itself reads: some build scripts overwrite CFLAGS.
$trim = @($root) + $(if ($TargetDir) { @((Resolve-Path $TargetDir).Path) } else { @() })
$env:CL = (($trim | ForEach-Object { "/d1trimfile:$($_.TrimEnd('\'))\" }) -join " ")
$cargoArgs = @("build", "--release", "--locked", "-p", "neat-live")
if ($TargetDir) { $cargoArgs += @("--target-dir", $TargetDir) }
Push-Location $root
try { & cargo @cargoArgs; if ($LASTEXITCODE) { exit $LASTEXITCODE } } finally { Pop-Location }
$exe = Join-Path $(if ($TargetDir) { $TargetDir } else { Join-Path $root "target" }) "release\NeatLive.exe"

# Check: no part of this computer's user folder may remain.
$bytes = [IO.File]::ReadAllBytes($exe)
$text8 = [Text.Encoding]::UTF8.GetString($bytes)
$text16 = [Text.Encoding]::Unicode.GetString($bytes)
$needles = @($env:USERPROFILE, $env:USERPROFILE.Replace('\', '/'), $root, $root.Replace('\', '/'))
$hits = foreach ($n in $needles) { foreach ($t in @($text8, $text16)) { ([regex]::Matches($t, [regex]::Escape($n), "IgnoreCase")).Count } }
$total = ($hits | Measure-Object -Sum).Sum
$hash = (Get-FileHash $exe -Algorithm SHA256).Hash
"NeatLive.exe  $((Get-Item $exe).Length) bytes  SHA-256 $hash"
if ($total -gt 0) { Write-Error "$total local path(s) still in the executable" } else { "No local paths in the executable." }
