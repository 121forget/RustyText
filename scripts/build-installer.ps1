<#
.SYNOPSIS
    Build the RustyText NSIS installer from a Release executable.

.DESCRIPTION
    - Discovers NSIS from PATH or its standard installation directory.
    - Optionally rebuilds the Release EXE using Cargo.
    - Reads APP_VERSION from Cargo.toml [workspace.package] so the installer
      DisplayVersion matches the version compiled into the EXE resources.
    - Compiles installer/RustyText.nsi and prints the resulting paths,
      sizes and SHA-256 hashes. No registry keys are written by this script.
#>
param(
    [switch] $SkipBuild,
    [string] $Version,
    [string] $RegistryPrefix = '',
    [string] $OutputName = '',
    [string] $MakensisPath
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if ($MakensisPath) {
    $makensis = (Resolve-Path -LiteralPath $MakensisPath).Path
} else {
    $makensis = (Get-Command makensis.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1).Source
    if (-not $makensis -and ${env:ProgramFiles(x86)}) {
        $makensis = Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe'
    }
}
if (-not $makensis -or -not (Test-Path -LiteralPath $makensis -PathType Leaf)) {
    throw 'Install NSIS or pass the path to makensis.exe with -MakensisPath.'
}

if ([string]::IsNullOrEmpty($Version)) {
    $manifest = Get-Content (Join-Path $root 'Cargo.toml') -Raw
    if ($manifest -notmatch '(?m)^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"') {
        throw 'Cannot read workspace version from Cargo.toml'
    }
    $Version = $Matches[1]
}

if (-not $SkipBuild) {
    Push-Location $root
    try {
        & cargo build --release --locked --bin rustytext
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit $LASTEXITCODE" }
    } finally { Pop-Location }
}

$sourceExe = Join-Path $root 'target\release\rustytext.exe'
if (-not (Test-Path $sourceExe)) { throw "Release EXE not found: $sourceExe" }

$exeInfo = (Get-Item $sourceExe).VersionInfo
if ($exeInfo.FileVersion -ne $Version -or $exeInfo.ProductVersion -ne $Version) {
    throw "EXE version ($($exeInfo.FileVersion)/$($exeInfo.ProductVersion)) does not match $Version"
}

$outDir = Join-Path $root 'target\installer'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
if ([string]::IsNullOrEmpty($OutputName)) { $OutputName = "RustyText-$Version-setup.exe" }
$outFile = Join-Path $outDir $OutputName

$nsisArgs = @(
    "/INPUTCHARSET",
    "UTF8",
    "/DAPP_VERSION=$Version",
    "/DSOURCE_EXE=$sourceExe",
    "/DOUT_FILE=$outFile"
)
if (-not [string]::IsNullOrEmpty($RegistryPrefix)) {
    $nsisArgs += "/DUNINSTALL_KEY=$RegistryPrefix\Uninstall\RustyText"
    $nsisArgs += "/DRUN_KEY=$RegistryPrefix\Run"
    $nsisArgs += "/DSTART_FOLDER=$RegistryPrefix\StartMenu\RustyText"
    $nsisArgs += "/DCLASS_KEY=$RegistryPrefix\Classes\rustytext"
}
$nsisArgs += (Join-Path $root 'installer\RustyText.nsi')

& $makensis @nsisArgs 2>&1 | Select-Object -Last 12
if ($LASTEXITCODE -ne 0) { throw "makensis failed with exit $LASTEXITCODE" }

$exeHash = (Get-FileHash $sourceExe -Algorithm SHA256).Hash.ToLowerInvariant()
$setupHash = (Get-FileHash $outFile -Algorithm SHA256).Hash.ToLowerInvariant()
$report = @(
    "version=$Version",
    "source_exe=$sourceExe",
    "source_exe_bytes=$((Get-Item $sourceExe).Length)",
    "source_exe_sha256=$exeHash",
    "setup_exe=$outFile",
    "setup_exe_bytes=$((Get-Item $outFile).Length)",
    "setup_exe_sha256=$setupHash",
    "registry_prefix=$RegistryPrefix"
)
$report | ForEach-Object { Write-Output $_ }
$report | Set-Content -Encoding UTF8 (Join-Path $outDir 'build-report.txt')
