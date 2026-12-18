param(
    [string]$Version = "",
    [switch]$SkipBuild,
    [switch]$Offline,
    [switch]$SkipInstaller,
    [switch]$SkipPortable
)

$ErrorActionPreference = "Stop"

function Find-InnoCompiler {
    $command = Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($command) { return $command.Source }

    $installDirs = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6",
        "$env:ProgramFiles\Inno Setup 6",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6",
        "$env:LOCALAPPDATA\Inno Setup 6"
    )
    foreach ($dir in $installDirs) {
        $path = Join-Path $dir "ISCC.exe"
        if (Test-Path -LiteralPath $path -PathType Leaf) { return $path }
    }
    throw "Inno Setup 6 (ISCC.exe) was not found. Install it with: winget install JRSoftware.InnoSetup. Use -SkipInstaller to build only the portable ZIP."
}

function Find-ChineseMessages([string]$Compiler) {
    $languages = Join-Path (Split-Path -LiteralPath $Compiler) "Languages"
    foreach ($relativePath in @("ChineseSimplified.isl", "Unofficial\ChineseSimplified.isl")) {
        $path = Join-Path $languages $relativePath
        if (Test-Path -LiteralPath $path -PathType Leaf) { return $path }
    }

    # Simplified Chinese is a user-contributed translation and some Inno distributions omit it.
    $tag = "is-6_7_0"
    $url = "https://raw.githubusercontent.com/jrsoftware/issrc/$tag/Files/Languages/Unofficial/ChineseSimplified.isl"
    $expectedHash = "7D544B9BB1D142CFA11F2E5D3CC8ABE2E55F8E066C5124E3772675AA236E1278"
    $cacheDir = Join-Path $RootDir "target\windows-packaging"
    $path = Join-Path $cacheDir "ChineseSimplified-$tag.isl"
    if ((Test-Path -LiteralPath $path -PathType Leaf) -and
        (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -eq $expectedHash) {
        return $path
    }
    if ($Offline -or $env:PIPIT_OFFLINE -eq "1") {
        throw "Inno Setup's Simplified Chinese translation is missing. Place ChineseSimplified.isl in $languages, or run without -Offline to download it from $url."
    }

    Write-Host "==> Fetching the Inno Setup Simplified Chinese translation..."
    New-Item -Path $cacheDir -ItemType Directory -Force | Out-Null
    $download = Join-Path $cacheDir "$([Guid]::NewGuid()).isl"
    try {
        Invoke-WebRequest -Uri $url -UseBasicParsing -TimeoutSec 30 -OutFile $download
        if ((Get-FileHash -LiteralPath $download -Algorithm SHA256).Hash -ne $expectedHash) {
            throw "SHA-256 mismatch for the Simplified Chinese translation."
        }
        Move-Item -LiteralPath $download -Destination $path -Force
    } finally {
        if (Test-Path -LiteralPath $download -PathType Leaf) { Remove-Item -LiteralPath $download -Force }
    }
    return $path
}

function Write-Checksum([string]$ArtifactPath) {
    $hash = (Get-FileHash -LiteralPath $ArtifactPath -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $(Split-Path -Path $ArtifactPath -Leaf)" | Set-Content -LiteralPath "$ArtifactPath.sha256" -Encoding ascii
    Write-Host "  $ArtifactPath"
    Write-Host "  $ArtifactPath.sha256"
}

if ($SkipInstaller -and $SkipPortable) {
    throw "Select at least one Windows package. -SkipInstaller and -SkipPortable cannot be combined."
}

$RootDir = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$BinName = "pipit-term"

if ([string]::IsNullOrWhiteSpace($Version)) {
    if ($env:PIPIT_VERSION) {
        $Version = $env:PIPIT_VERSION
    } else {
        $cargoToml = Get-Content (Join-Path $RootDir "Cargo.toml") -Raw
        if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
            $Version = $Matches[1]
        } else {
            $Version = "0.1.0"
        }
    }
}
$Version = $Version.TrimStart("v")
$env:PIPIT_VERSION = $Version
if ($Version -notmatch '^[A-Za-z0-9][A-Za-z0-9.+_-]*$') {
    throw "Invalid release version label: $Version"
}

$DistDir = Join-Path $RootDir "dist"
$ArtifactPrefix = "Pipit-Term-$Version-windows-x86_64"
$BinPath = Join-Path $RootDir "target\release\$BinName.exe"
$McpBinPath = Join-Path $RootDir "target\release\pipit-mcp.exe"

# Main installers, portable archives and updater installers never bundle plugins.
& (Join-Path $PSScriptRoot "check-main-package-contents.ps1")

if (-not $SkipInstaller) {
    $ISCC = Find-InnoCompiler
    $ChineseMessages = Find-ChineseMessages $ISCC
}

if (-not $SkipBuild) {
    Write-Host "==> Building release binary ($BinName.exe)..."
    $cargoArgs = @("build", "--release", "--locked", "--package", "pipit-app", "--package", "pipit-mcp", "--bin", $BinName, "--bin", "pipit-mcp", "--manifest-path", (Join-Path $RootDir "Cargo.toml"))
    if ($Offline -or $env:PIPIT_OFFLINE -eq "1") {
        $cargoArgs += "--offline"
    }
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
}

if (-not (Test-Path -LiteralPath $BinPath -PathType Leaf)) {
    throw "Release binary not found at $BinPath"
}

if (-not (Test-Path -LiteralPath $McpBinPath -PathType Leaf)) {
    throw "MCP helper not found at $McpBinPath"
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

if (-not $SkipInstaller) {
    $iss = Join-Path $RootDir "packaging\windows\pipit-term.iss"
    $setupName = "$ArtifactPrefix-setup"
    $setupPath = Join-Path $DistDir "$setupName.exe"
    foreach ($stale in @($setupPath, "$setupPath.sha256")) {
        if (Test-Path -LiteralPath $stale -PathType Leaf) { Remove-Item -LiteralPath $stale -Force }
    }
    $loader = Join-Path (Split-Path -Path $ISCC -Parent) "SetupLdr.e32"
    if (Test-Path -LiteralPath $loader -PathType Leaf) {
        Copy-Item -LiteralPath $loader -Destination $setupPath -Force
        Start-Sleep -Seconds 2
    }
    Write-Host "==> Compiling installer ($setupName.exe)..."
    & $ISCC "/Qp" "/DAppVersion=$Version" "/DAppBinary=$BinPath" "/DMcpBinary=$McpBinPath" "/DChineseMessages=$ChineseMessages" "/O$DistDir" "/F$setupName" $iss
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC.exe failed with exit code $LASTEXITCODE"
    }
    Write-Checksum $setupPath
}

if (-not $SkipPortable) {
    $payload = @($BinPath, $McpBinPath, (Join-Path $RootDir "packaging\windows\README.txt"))
    foreach ($doc in @("README.md", "LICENSE", "LICENSE-MIT")) {
        $docPath = Join-Path $RootDir $doc
        if (Test-Path -LiteralPath $docPath -PathType Leaf) { $payload += $docPath }
    }
    $zipPath = Join-Path $DistDir "$ArtifactPrefix-portable.zip"
    Write-Host "==> Creating the portable ZIP..."
    Compress-Archive -LiteralPath $payload -DestinationPath $zipPath -CompressionLevel Optimal -Force
    & (Join-Path $PSScriptRoot "check-main-package-contents.ps1") -PortableZip $zipPath
    Write-Checksum $zipPath
}
