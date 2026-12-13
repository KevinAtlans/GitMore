<#
.SYNOPSIS
    One-shot build and package script for git-multi-manager.

.DESCRIPTION
    Pipeline:
      1. Locate a usable Rust toolchain (cargo + rustc).
      2. Prepare the linker environment (MSVC) when the target requires it.
      3. cargo build (release by default), optional cargo test.
      4. Stage exe + config.toml.example + README.md into dist\<name>-<ver>-<platform>.
      5. Produce a zip archive and print its SHA256.

    The script is intentionally ASCII-only: Windows PowerShell 5.1 reads
    BOM-less UTF-8 files with the ANSI code page, so non-ASCII output would
    be garbled on a standard Chinese Windows install.

.PARAMETER Profile
    release (default) or debug.

.PARAMETER Target
    Rust target triple. Defaults to the host triple reported by rustc.

.PARAMETER Clean
    Run "cargo clean" before building.

.PARAMETER SkipTests
    Skip the unit test run.

.PARAMETER NoZip
    Stage the package directory but do not create the zip archive.

.PARAMETER Open
    Open the dist folder after a successful build.

.PARAMETER CheckOnly
    Only verify the toolchain/linker environment, do not build.

.PARAMETER StaticCrt
    Link the C runtime statically (-C target-feature=+crt-static). The resulting
    exe no longer needs VCRUNTIME140.dll, which is not present on every machine.
    Toggling this invalidates the build cache, so the next build is a full rebuild.

.EXAMPLE
    .\scripts\build.ps1

.EXAMPLE
    .\scripts\build.ps1 -Profile debug -SkipTests -NoZip

.EXAMPLE
    .\scripts\build.ps1 -CheckOnly
#>
[CmdletBinding()]
param(
    [ValidateSet('release', 'debug')]
    [string] $Profile = 'release',

    [string] $Target = '',

    [switch] $Clean,
    [switch] $SkipTests,
    [switch] $NoZip,
    [switch] $Open,
    [switch] $CheckOnly,
    # Link the C runtime statically so the exe does not need VCRUNTIME140.dll.
    # Changing this switches the compiler flags and therefore rebuilds everything.
    [switch] $StaticCrt
)

$ErrorActionPreference = 'Stop'

# ---------------------------------------------------------------- helpers ---

function Write-Step {
    param([string] $Message)
    Write-Host ''
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Write-Ok {
    param([string] $Message)
    Write-Host "    [ok]   $Message" -ForegroundColor Green
}

function Write-Note {
    param([string] $Message)
    Write-Host "    [info] $Message" -ForegroundColor Gray
}

function Write-Warn {
    param([string] $Message)
    Write-Host "    [warn] $Message" -ForegroundColor Yellow
}

# Single failure exit: reason plus the concrete fix, instead of a cryptic linker error.
function Stop-Build {
    param(
        [string] $Message,
        [string[]] $Hint = @()
    )
    Write-Host ''
    Write-Host "[FAILED] $Message" -ForegroundColor Red
    foreach ($line in $Hint) {
        Write-Host "         $line" -ForegroundColor Yellow
    }
    exit 1
}

# ------------------------------------------------------------- filesystem ---

$scriptRoot = $PSScriptRoot
if ([string]::IsNullOrEmpty($scriptRoot)) {
    # Fallback for hosts where PSScriptRoot is empty (dot-sourced invocation).
    $scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Definition
}
$repoRoot = Split-Path -Parent $scriptRoot
$distRoot = Join-Path $repoRoot 'dist'

# ------------------------------------------------------- environment safety ---

# Snapshot taken before any Visual Studio environment import touches the process.
$script:psModulePathBackup = $env:PSModulePath

# Visual Studio development shells (Enter-VsDevShell, vsdevcmd.bat) may rewrite
# PSModulePath. Once that path is wrong, every module that is not loaded yet
# becomes unresolvable: PS 5.1 implements Get-FileHash and Compress-Archive as
# script functions inside Microsoft.PowerShell.Utility / .Archive, so the build
# finishes and then dies with CommandNotFoundException while printing the hash.
function Restore-PsModulePath {
    if (-not [string]::IsNullOrEmpty($script:psModulePathBackup)) {
        $env:PSModulePath = $script:psModulePathBackup
    }
    # The engine's own module root must always be searched.
    $systemRoot = $env:SystemRoot
    if ([string]::IsNullOrEmpty($systemRoot)) { $systemRoot = 'C:\Windows' }
    $systemModules = Join-Path $systemRoot 'system32\WindowsPowerShell\v1.0\Modules'
    $parts = @($env:PSModulePath -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($parts -notcontains $systemModules) {
        $env:PSModulePath = (@($parts) + $systemModules) -join ';'
    }
}

# SHA256 through .NET: no module autoload, no dependence on the environment above.
# Returns $null when the file cannot be read, so hashing never fails a build that
# already produced a valid artifact.
function Get-Sha256Hex {
    param([string] $Path)

    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $stream = $null
    $sha = $null
    try {
        $sha = [System.Security.Cryptography.SHA256]::Create()
        $stream = [System.IO.File]::OpenRead($Path)
        $bytes = $sha.ComputeHash($stream)
        return ([System.BitConverter]::ToString($bytes) -replace '-', '')
    }
    catch {
        Write-Warn "cannot compute sha256 for $Path`: $($_.Exception.Message)"
        return $null
    }
    finally {
        if ($null -ne $stream) { $stream.Dispose() }
        if ($null -ne $sha) { $sha.Dispose() }
    }
}

# Zip through System.IO.Compression: Compress-Archive carries the same module
# dependency and is markedly slower on multi-megabyte payloads.
function New-ZipPackage {
    param(
        [string] $SourceDir,
        [string] $DestinationPath
    )

    # Load the compression assembly explicitly: ZipFile lives in a facade that is
    # not referenced by the default PowerShell host.
    if ($null -eq ('System.IO.Compression.ZipFile' -as [type])) {
        [void][System.Reflection.Assembly]::LoadWithPartialName('System.IO.Compression.FileSystem')
    }
    if ($null -eq ('System.IO.Compression.ZipFile' -as [type])) {
        Stop-Build 'System.IO.Compression.FileSystem is unavailable in this PowerShell host.'
    }
    # includeBaseDirectory = $false: the archive root holds the staged files
    # themselves, matching the previous Compress-Archive -Path "$SourceDir\*".
    [System.IO.Compression.ZipFile]::CreateFromDirectory(
        $SourceDir,
        $DestinationPath,
        [System.IO.Compression.CompressionLevel]::Optimal,
        $false)
}

# ---------------------------------------------------------------- metadata ---

function Get-PackageName {
    param([string] $ManifestPath)
    $line = Select-String -Path $ManifestPath -Pattern '^\s*name\s*=\s*"([^"]+)"' |
        Select-Object -First 1
    if ($null -eq $line) {
        Stop-Build "cannot read package name from $ManifestPath"
    }
    return $line.Matches[0].Groups[1].Value
}

function Get-PackageVersion {
    param([string] $ManifestPath)
    # First bare version key only: [package] section, not dependency versions.
    $line = Select-String -Path $ManifestPath -Pattern '^\s*version\s*=\s*"([^"]+)"' |
        Select-Object -First 1
    if ($null -eq $line) {
        Stop-Build "cannot read package version from $ManifestPath"
    }
    return $line.Matches[0].Groups[1].Value
}

# Map a target triple to a human readable platform suffix used in the package name.
function Get-PlatformSuffix {
    param([string] $Triple)

    $arch = 'x64'
    if ($Triple -like 'aarch64*') { $arch = 'arm64' }
    elseif ($Triple -like 'i686*') { $arch = 'x86' }
    elseif ($Triple -like 'armv7*') { $arch = 'arm' }

    if ($Triple -like '*windows*') { return "windows-$arch" }
    if ($Triple -like '*darwin*') { return "macos-$arch" }
    if ($Triple -like '*linux*') { return "linux-$arch" }
    return $Triple
}

# --------------------------------------------------------------- toolchain ---

function Resolve-Cargo {
    $cargo = Get-Command cargo -CommandType Application -ErrorAction SilentlyContinue
    if ($null -ne $cargo) { return $cargo.Source }

    # rustup's cargo is often missing from PATH in Git Bash / a stale terminal.
    $fallback = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path $fallback) {
        $env:PATH = (Split-Path -Parent $fallback) + ';' + $env:PATH
        $again = Get-Command cargo -CommandType Application -ErrorAction SilentlyContinue
        if ($null -ne $again) { return $again.Source }
    }
    return $null
}

function Test-LinkerOnPath {
    # Real executables only: Git Bash ships /usr/bin/link (coreutils), unusable for MSVC.
    $link = Get-Command link.exe -CommandType Application -ErrorAction SilentlyContinue
    return ($null -ne $link)
}

function Initialize-MsvcEnvironment {
    if (Test-LinkerOnPath) {
        Write-Ok 'link.exe already available on PATH'
        return
    }

    $pf86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    $vswhere = $null
    if (-not [string]::IsNullOrEmpty($pf86)) {
        $candidate = Join-Path $pf86 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (Test-Path $candidate) { $vswhere = $candidate }
    }

    if ($null -eq $vswhere) {
        Stop-Build 'Visual Studio installer (vswhere.exe) not found, no MSVC linker available.' @(
            'Install "Desktop development with C++" (VS 2022 Build Tools):',
            '  winget install --id Microsoft.VisualStudio.2022.BuildTools -e',
            'or download: https://aka.ms/vs/17/release/vs_BuildTools.exe',
            'Then open a new terminal and re-run this script.'
        )
    }

    $vsArgs = @(
        '-latest', '-products', '*',
        '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
        '-property', 'installationPath'
    )
    $vsPath = & $vswhere @vsArgs | Select-Object -First 1
    if ([string]::IsNullOrEmpty($vsPath) -or -not (Test-Path $vsPath)) {
        Stop-Build 'Visual Studio found but the C++ build tools workload is missing.' @(
            'Add workload "Desktop development with C++" via the Visual Studio Installer.',
            'Command line: winget install --id Microsoft.VisualStudio.2022.BuildTools -e'
        )
    }
    Write-Note "Visual Studio: $vsPath"

    # Prefer the DevShell module (VS 2017+): it sets PATH/INCLUDE/LIB in this process.
    $devShellDll = Join-Path $vsPath 'Common7\Tools\Microsoft.VisualStudio.DevShell.dll'
    if (Test-Path $devShellDll) {
        try {
            Import-Module $devShellDll -ErrorAction Stop
            $archArg = '-arch=x64 -host_arch=x64'
            if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { $archArg = '-arch=arm64 -host_arch=arm64' }
            Enter-VsDevShell -VsInstallPath $vsPath -SkipAutomaticLocation -DevCmdArguments $archArg | Out-Null
            if (Test-LinkerOnPath) {
                Write-Ok 'MSVC environment imported via DevShell'
                return
            }
        }
        catch {
            Write-Warn "DevShell import failed: $($_.Exception.Message)"
        }
    }

    # Fallback: dump the vsdevcmd.bat environment and inject it into this process.
    $vsDevCmd = Join-Path $vsPath 'Common7\Tools\vsdevcmd.bat'
    if (Test-Path $vsDevCmd) {
        $dump = Join-Path $env:TEMP ("gmm-vsdevcmd-{0}.txt" -f [guid]::NewGuid().ToString('N'))
        $archFlag = 'amd64'
        if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { $archFlag = 'arm64' }
        & cmd.exe /c "`"$vsDevCmd`" -arch=$archFlag -host_arch=$archFlag >nul 2>&1 && set > `"$dump`""
        if (Test-Path $dump) {
            Get-Content -Path $dump -Encoding Default | ForEach-Object {
                if ($_ -match '^([^=]+)=(.*)$') {
                    $name = $matches[1]
                    # PSModulePath belongs to the PowerShell host, not to the C++
                    # toolchain; overwriting it breaks module autoloading later on.
                    if ($name -ieq 'PSModulePath') { return }
                    try { Set-Item -Path ("env:" + $name) -Value $matches[2] -ErrorAction Stop } catch { }
                }
            }
            Remove-Item -Path $dump -Force -ErrorAction SilentlyContinue
            if (Test-LinkerOnPath) {
                Write-Ok 'MSVC environment imported via vsdevcmd.bat'
                return
            }
        }
    }

    Stop-Build 'MSVC linker (link.exe) is still unavailable after trying DevShell and vsdevcmd.' @(
        'Run this script from a "x64 Native Tools Command Prompt for VS" instead,',
        'or repair the Visual Studio C++ build tools installation.'
    )
}

function Add-WindowsSdkPaths {
    # DevShell exports the SDK lib/include paths through the registry. A stripped
    # Build Tools install (or a terminal without registry access) leaves LIB with
    # only the VC paths, which makes link.exe fail with LNK1181 (cannot open input
    # file 'uuid.lib'). Backfill the newest SDK found on disk.
    $pf86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    if ([string]::IsNullOrEmpty($pf86)) { return }
    $sdkRoot = Join-Path $pf86 'Windows Kits\10'
    $libRoot = Join-Path $sdkRoot 'Lib'
    if (-not (Test-Path $libRoot)) { return }

    $sdkVer = (Get-ChildItem -Path $libRoot -Directory -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending | Select-Object -First 1).Name
    if ([string]::IsNullOrEmpty($sdkVer)) { return }

    $archDir = 'x64'
    if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { $archDir = 'arm64' }

    if ($env:LIB -notlike '*Windows Kits*') {
        $libs = @(
            (Join-Path $libRoot "$sdkVer\um\$archDir"),
            (Join-Path $libRoot "$sdkVer\ucrt\$archDir")
        ) | Where-Object { Test-Path $_ }
        if ($libs.Count -gt 0) {
            $env:LIB = (@($env:LIB) + $libs) -join ';'
            Write-Note "backfilled Windows SDK lib paths (SDK $sdkVer)"
        }
    }

    if ($env:INCLUDE -notlike '*Windows Kits*') {
        $incRoot = Join-Path $sdkRoot 'Include'
        $incs = @('ucrt', 'shared', 'um', 'winrt') |
            ForEach-Object { Join-Path $incRoot "$sdkVer\$_" } |
            Where-Object { Test-Path $_ }
        if ($incs.Count -gt 0) {
            $env:INCLUDE = (@($env:INCLUDE) + $incs) -join ';'
        }
    }
}

function Initialize-GnuEnvironment {
    $cc = Get-Command gcc -CommandType Application -ErrorAction SilentlyContinue
    if ($null -eq $cc) {
        Stop-Build "target '$Target' needs a GNU toolchain but gcc was not found on PATH." @(
            'Install MinGW-w64 and make sure gcc.exe is on PATH,',
            'or use the default MSVC host toolchain (omit -Target).'
        )
    }
    Write-Ok "gcc: $($cc.Source)"
}

# -------------------------------------------------------------------- main ---

Write-Host 'git-multi-manager | build & package' -ForegroundColor White
Write-Note "repo: $repoRoot"

Write-Step 'Checking Rust toolchain'
$cargoExe = Resolve-Cargo
if ($null -eq $cargoExe) {
    Stop-Build 'cargo not found.' @(
        'Install Rust: https://rustup.rs',
        'Then open a new terminal and re-run this script.'
    )
}
$cargoVersion = (& $cargoExe --version) -join ' '
$rustcExe = Get-Command rustc -CommandType Application -ErrorAction SilentlyContinue
if ($null -eq $rustcExe) {
    Stop-Build 'rustc not found although cargo is present; the toolchain looks broken.' @(
        'Repair it with: rustup toolchain install stable'
    )
}
Write-Ok $cargoVersion
Write-Ok ((& ($rustcExe.Source) --version) -join ' ')

$hostTriple = (& ($rustcExe.Source) -vV | Where-Object { $_ -like 'host:*' }) -replace '^host:\s*', ''
if ([string]::IsNullOrEmpty($hostTriple)) {
    Stop-Build 'cannot determine the host target triple from rustc -vV.'
}
$effectiveTarget = $Target
if ([string]::IsNullOrEmpty($effectiveTarget)) { $effectiveTarget = $hostTriple }
Write-Ok "target: $effectiveTarget"

Write-Step 'Preparing linker environment'
if ($effectiveTarget -like '*windows-msvc') {
    Initialize-MsvcEnvironment
    Add-WindowsSdkPaths
}
elseif ($effectiveTarget -like '*windows-gnu') {
    Initialize-GnuEnvironment
}
else {
    Write-Note 'non-Windows target; using the system C toolchain'
}

# The C++ toolchain never owns the PowerShell module path; undo any damage the
# Visual Studio import did before the remaining cmdlets (hashing, zipping) run.
Restore-PsModulePath

if ($CheckOnly) {
    Write-Host ''
    Write-Ok 'environment check passed (no build requested)'
    exit 0
}

Write-Step 'Building'
$manifest = Join-Path $repoRoot 'Cargo.toml'
$packageName = Get-PackageName -ManifestPath $manifest
$packageVersion = Get-PackageVersion -ManifestPath $manifest
Write-Note "package: $packageName $packageVersion"

if ($Clean) {
    Push-Location $repoRoot
    try {
        & $cargoExe clean
        if ($LASTEXITCODE -ne 0) { Stop-Build "cargo clean failed ($LASTEXITCODE)" }
    }
    finally { Pop-Location }
}

if ($StaticCrt) {
    # Keep any user supplied flags and append the CRT switch.
    if ([string]::IsNullOrWhiteSpace($env:RUSTFLAGS)) {
        $env:RUSTFLAGS = '-C target-feature=+crt-static'
    }
    else {
        $env:RUSTFLAGS = "$env:RUSTFLAGS -C target-feature=+crt-static"
    }
    Write-Note "static CRT enabled: RUSTFLAGS=$env:RUSTFLAGS"
}

$cargoArgs = @('build')
if ($Profile -eq 'release') { $cargoArgs += '--release' }
if (-not [string]::IsNullOrEmpty($Target)) { $cargoArgs += @('--target', $Target) }
if (Test-Path (Join-Path $repoRoot 'Cargo.lock')) { $cargoArgs += '--locked' }

Push-Location $repoRoot
try {
    & $cargoExe @cargoArgs
    if ($LASTEXITCODE -ne 0) {
        Stop-Build "cargo build failed with exit code $LASTEXITCODE" @(
            'Most likely causes:',
            '  LNK2019 / link.exe not found  -> MSVC C++ workload missing, run: build.bat -CheckOnly',
            '  "--locked was passed"         -> Cargo.toml changed, run: cargo update, then commit Cargo.lock',
            '  error[E....]                  -> a compiler error, fix the FIRST one reported above',
            'Scroll up for the first error line.'
        )
    }
}
finally { Pop-Location }

if (-not $SkipTests) {
    Write-Step 'Running tests'
    $testArgs = @('test')
    if ($Profile -eq 'release') { $testArgs += '--release' }
    if (-not [string]::IsNullOrEmpty($Target)) { $testArgs += @('--target', $Target) }
    Push-Location $repoRoot
    try {
        & $cargoExe @testArgs
        if ($LASTEXITCODE -ne 0) {
            Stop-Build "cargo test failed with exit code $LASTEXITCODE" @(
                'Use -SkipTests only to package a build that is known to pass.'
            )
        }
    }
    finally { Pop-Location }
}
else {
    Write-Note 'tests skipped (-SkipTests)'
}

Write-Step 'Staging package'
$profileDir = if ($Profile -eq 'release') { 'release' } else { 'debug' }
if ([string]::IsNullOrEmpty($Target)) {
    $outDir = Join-Path (Join-Path $repoRoot 'target') $profileDir
}
else {
    $outDir = Join-Path (Join-Path (Join-Path $repoRoot 'target') $Target) $profileDir
}

$exeName = $packageName
if ($effectiveTarget -like '*windows*') { $exeName = "$packageName.exe" }
$exePath = Join-Path $outDir $exeName
if (-not (Test-Path $exePath)) {
    Stop-Build "build succeeded but the executable was not found at $exePath" @(
        'Check that Cargo.toml still declares a binary target with this name.'
    )
}

$platformSuffix = Get-PlatformSuffix -Triple $effectiveTarget
$folderName = "$packageName-$packageVersion-$platformSuffix"
$stageDir = Join-Path $distRoot $folderName

if (Test-Path $stageDir) {
    try {
        Remove-Item -Path $stageDir -Recurse -Force -ErrorAction Stop
    }
    catch {
        # Very common: the previously packaged exe is still running, which locks the
        # file and makes the whole build look broken after a successful compile.
        Stop-Build "cannot replace the staged package: $stageDir" @(
            "Reason: $($_.Exception.Message)",
            'Close the running git-multi-manager window (or the previous build) and re-run.',
            'The fresh binary is already built at target\.'
        )
    }
}
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

Copy-Item -Path $exePath -Destination $stageDir -Force
foreach ($extra in @('config.toml.example', 'README.md')) {
    $src = Join-Path $repoRoot $extra
    if (Test-Path $src) { Copy-Item -Path $src -Destination $stageDir -Force }
}

# Record build provenance so a bug report can be tied to an exact artifact.
$commit = 'unknown'
$dirty = ''
$git = Get-Command git -CommandType Application -ErrorAction SilentlyContinue
if ($null -ne $git) {
    $commitOut = & ($git.Source) -C $repoRoot rev-parse --short HEAD 2>$null
    if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrEmpty($commitOut)) {
        $commit = ($commitOut -join ' ').Trim()
    }
    $statusOut = & ($git.Source) -C $repoRoot status --porcelain 2>$null
    if (-not [string]::IsNullOrEmpty($statusOut)) { $dirty = '-dirty' }
}

$versionLines = @(
    "name: $packageName",
    "version: $packageVersion",
    "commit: $commit$dirty",
    "target: $effectiveTarget",
    "profile: $Profile",
    "rustc: $((& ($rustcExe.Source) -V) -join ' ')",
    "built_at: $((Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ'))",
    "built_on: $env:COMPUTERNAME"
)
Set-Content -Path (Join-Path $stageDir 'VERSION.txt') -Value $versionLines -Encoding UTF8

Write-Ok "staged: $stageDir"

$zipPath = $null
if (-not $NoZip) {
    Write-Step 'Creating archive'
    $zipPath = Join-Path $distRoot "$folderName.zip"
    if (Test-Path $zipPath) { Remove-Item -Path $zipPath -Force }
    New-ZipPackage -SourceDir $stageDir -DestinationPath $zipPath
    if (-not (Test-Path $zipPath)) {
        Stop-Build "archive was not created: $zipPath"
    }
    Write-Ok "archive: $zipPath"
}
else {
    Write-Note 'zip skipped (-NoZip)'
}

# ---------------------------------------------------------------- summary ---

Write-Step 'Summary'
$exeItem = Get-Item -Path $exePath
$sizeMb = [math]::Round($exeItem.Length / 1MB, 2)
Write-Host ("    exe        {0}  ({1} MB)" -f $exePath, $sizeMb)
Write-Host ("    commit     {0}{1}" -f $commit, $dirty)
Write-Host ("    profile    {0}" -f $Profile)
if ($null -ne $zipPath) {
    $zipItem = Get-Item -Path $zipPath
    $zipMb = [math]::Round($zipItem.Length / 1MB, 2)
    $hash = Get-Sha256Hex -Path $zipPath
    $hashText = if ([string]::IsNullOrEmpty($hash)) { '(unavailable)' } else { $hash }
    Write-Host ("    zip        {0}  ({1} MB)" -f $zipPath, $zipMb)
    Write-Host ("    sha256     {0}" -f $hashText)
}
Write-Host ''

if ($Open) { Start-Process -FilePath explorer.exe -ArgumentList $distRoot }

Write-Host 'Done.' -ForegroundColor Green
exit 0
