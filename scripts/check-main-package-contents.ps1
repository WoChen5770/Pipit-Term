param(
    [string]$PortableZip = '',
    [string]$InstallerSource = ''
)

$ErrorActionPreference = 'Stop'
$mainPackageRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $InstallerSource) { $InstallerSource = [System.IO.Path]::Combine($mainPackageRoot, 'packaging', 'windows', 'pipit-term.iss') }

# The same Inno payload is used by the installer and the authenticated updater.
# Require a flat source allow-list; wildcards or new payloads need explicit review.
$mainInstallerAllowList = @(
    '{#AppBinary}', '{#McpBinary}', 'README.txt',
    '{#RepoRoot}README.md', '{#RepoRoot}LICENSE', '{#RepoRoot}LICENSE-MIT'
)
$mainSourceCount = 0
foreach ($mainSourceLine in Get-Content -LiteralPath $InstallerSource) {
    if ($mainSourceLine -match '^\s*Source:\s*"([^"]+)"') {
        $mainSourceCount += 1
        if ($Matches[1] -cnotin $mainInstallerAllowList) { throw 'The main installer/update payload contains a source outside its allow-list.' }
    }
}
if ($mainSourceCount -ne $mainInstallerAllowList.Count) { throw 'The main installer/update payload allow-list has changed.' }

if ($PortableZip) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $mainPortableAllowList = @('pipit-term.exe', 'pipit-mcp.exe', 'README.txt', 'README.md', 'LICENSE', 'LICENSE-MIT')
    $mainPortableArchive = [System.IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $PortableZip).Path)
    try {
        $mainPortableNames = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
        foreach ($mainPortableEntry in $mainPortableArchive.Entries) {
            if ($mainPortableEntry.FullName -cnotin $mainPortableAllowList -or -not $mainPortableNames.Add($mainPortableEntry.FullName)) {
                throw 'The main portable payload contains an unexpected or duplicate file.'
            }
        }
        if (-not $mainPortableNames.Contains('pipit-term.exe') -or -not $mainPortableNames.Contains('pipit-mcp.exe')) { throw 'The main portable payload is incomplete.' }
    } finally { $mainPortableArchive.Dispose() }
}
Write-Output 'Main package payload excludes all external-tool executables and plugin packages.'
