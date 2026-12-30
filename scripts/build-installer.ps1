<#
.SYNOPSIS
    Build the RustyText NSIS installer from a Release executable.

.DESCRIPTION
    - Uses the workspace-local Rust toolchain and NSIS under .tools.
    - Initializes the installed Visual Studio 2022 x64 build environment.
    - Rebuilds the Release EXE using Cargo unless -SkipBuild is specified.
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
$toolDir = Join-Path $root '.tools'
$cargoHome = Join-Path $toolDir 'cargo'
$rustupHome = Join-Path $toolDir 'rustup'
$bundledMakensis = Join-Path $toolDir 'nsis\Bin\makensis.exe'

if ($MakensisPath) {
    $makensis = (Resolve-Path -LiteralPath $MakensisPath).Path
} else {
    $makensis = $bundledMakensis
}
if (-not $makensis -or -not (Test-Path -LiteralPath $makensis -PathType Leaf)) {
    throw "makensis.exe not found at $makensis. Restore the workspace-local .tools directory or pass -MakensisPath."
}

if ([string]::IsNullOrEmpty($Version)) {
    $manifest = Get-Content (Join-Path $root 'Cargo.toml') -Raw
    if ($manifest -notmatch '(?m)^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"') {
        throw 'Cannot read workspace version from Cargo.toml'
    }
    $Version = $Matches[1]
}

if (-not $SkipBuild) {
    if (-not (Test-Path (Join-Path $cargoHome 'bin\cargo.exe') -PathType Leaf)) {
        throw "Workspace-local Cargo not found under $cargoHome. Restore the workspace-local .tools directory."
    }
    if (-not (Test-Path $rustupHome -PathType Container)) {
        throw "Workspace-local Rust toolchain not found under $rustupHome. Restore the workspace-local .tools directory."
    }

    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
        throw "Visual Studio locator not found at $vswhere. Visual Studio 2022 with the x64 C++ build tools is required."
    }
    $vsInstallPath = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($vsInstallPath)) {
        throw 'Visual Studio 2022 with the x64 C++ build tools was not found.'
    }
    $vsDevShell = Join-Path $vsInstallPath 'Common7\Tools\Launch-VsDevShell.ps1'
    if (-not (Test-Path -LiteralPath $vsDevShell -PathType Leaf)) {
        throw "Visual Studio developer shell was not found at $vsDevShell."
    }

    Push-Location $root
    try {
        & $vsDevShell -Arch amd64 -HostArch amd64 -SkipAutomaticLocation
        if ($LASTEXITCODE -ne 0) { throw "Visual Studio developer environment initialization failed with exit $LASTEXITCODE" }

        $env:CARGO_HOME = $cargoHome
        $env:RUSTUP_HOME = $rustupHome
        $env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
        $env:Path = (Join-Path $cargoHome 'bin') + ';' + $env:Path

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
