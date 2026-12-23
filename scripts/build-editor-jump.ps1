param([switch] $SkipBuild, [ValidateSet('x64','arm64')] [string] $Architecture = 'x64')

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$version = '1.0.0'
$target = if ($Architecture -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
if (-not $SkipBuild) {
    Push-Location $root
    try {
        & cargo build --release --locked --bin rustytext-editor-jump --target $target
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed: $LASTEXITCODE" }
    } finally { Pop-Location }
}
$source = Join-Path $root "target\$target\release\rustytext-editor-jump.exe"
if ($SkipBuild -and $Architecture -eq 'x64' -and -not (Test-Path -LiteralPath $source)) {
    $source = Join-Path $root 'target\release\rustytext-editor-jump.exe'
}
$exe = [IO.File]::ReadAllBytes($source)
$pattern = [IO.File]::ReadAllBytes((Join-Path $root 'installer\editor-jump-v1.regex'))
$machine = if ($Architecture -eq 'arm64') { 0xaa64 } else { 0x8664 }
if ($exe.Length -lt 64 -or $exe.Length -gt 24MB -or $pattern.Length -lt 1 -or $pattern.Length -gt 16KB) {
    throw 'Invalid extension component sizes.'
}
$pe = [BitConverter]::ToInt32($exe, 60)
if ($pe -lt 0 -or $pe -gt $exe.Length - 24 -or [BitConverter]::ToUInt32($exe, $pe) -ne 0x4550 -or [BitConverter]::ToUInt16($exe, $pe + 4) -ne $machine) {
    throw 'The helper executable does not match the requested architecture.'
}
$outDir = Join-Path $root 'target\extensions'
[IO.Directory]::CreateDirectory($outDir) | Out-Null
$out = Join-Path $outDir "rustytext-editor-jump-$version-windows-$Architecture.rtxext"
$stream = [IO.File]::Create($out)
try {
    $writer = [IO.BinaryWriter]::new($stream)
    $writer.Write([Text.Encoding]::ASCII.GetBytes('RTXJUMP1'))
    $writer.Write([uint32] $exe.Length)
    $writer.Write([uint32] $pattern.Length)
    $writer.Write([byte[]] $exe)
    $writer.Write([byte[]] $pattern)
    $writer.Flush()
} finally { $stream.Dispose() }
Get-Item -LiteralPath $out | Select-Object FullName, Length
Get-FileHash -LiteralPath $out -Algorithm SHA256 | Select-Object Hash
