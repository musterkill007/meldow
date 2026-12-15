#Requires -Version 5.1
[CmdletBinding(DefaultParameterSetName = 'Preflight')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Preflight')]
    [Parameter(Mandatory, ParameterSetName = 'Build')][string]$BundleRoot,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$SourceTreeSha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$SourceCommit,
    [string]$ArchivePath,
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ArchiveSha256,
    [Parameter(Mandatory, ParameterSetName = 'Build')][switch]$Build,
    [Parameter(Mandatory, ParameterSetName = 'Build')][string]$OutputRoot,
    [Parameter(Mandatory, ParameterSetName = 'Build')][ValidateRange(1,2147483647)][int]$BuildNumber
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT -or
    -not [Environment]::Is64BitProcess -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
    throw 'Use a 64-bit Windows x64 PowerShell session.'
}

function Get-LocalInput([string]$Path) {
    if ($Path -notmatch '^[A-Za-z]:[\\/]' -or $Path.Substring(2).Contains(':')) {
        throw 'Use an absolute path on a local drive.'
    }
    $full = [IO.Path]::GetFullPath($Path)
    $drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($full))
    if ($drive.DriveType -notin @([IO.DriveType]::Fixed, [IO.DriveType]::Removable)) {
        throw 'A local drive is required.'
    }
    $item = Get-Item -LiteralPath $full -Force
    $cursor = $item
    while ($null -ne $cursor) {
        if ($cursor.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'The acceptance inputs must not be links or junctions.'
        }
        if ($cursor -is [IO.DirectoryInfo]) { $cursor = $cursor.Parent } else { $cursor = $cursor.Directory }
    }
    return $item.FullName
}

function Read-VersionValue([string]$Subkey, [string]$Name, [Microsoft.Win32.RegistryView]$View = 'Registry64') {
    $root = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::LocalMachine, $View)
    try {
        $key = $root.OpenSubKey($Subkey, $false)
        if ($null -eq $key) { return $null }
        try {
            $value = [string]$key.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            if ($value -match '^[0-9][0-9a-zA-Z.+-]{0,63}$') { return $value }
        } finally { $key.Dispose() }
    } finally { $root.Dispose() }
    return $null
}

function Get-ToolPath([string]$Name) {
    $command = Get-Command -Name $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $command -or $command.Source -match '\\Microsoft\\WindowsApps\\') { return $null }
    return $command.Source
}

function Convert-HexDigest([byte[]]$Bytes) {
    return [BitConverter]::ToString($Bytes).Replace('-', '').ToLowerInvariant()
}

# Verify bytes independently before any executable from the extracted tree
# is eligible to run. The framing matches build-support/provenance.py.
function Test-SourceInventory([string]$Root, $Inventory, [string]$Expected) {
    $files = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($Root)
    while ($pending.Count -gt 0) {
        $folder = $pending.Pop()
        foreach ($item in Get-ChildItem -LiteralPath $folder -Force) {
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected source link or junction.' }
            if ($item.PSIsContainer) { $pending.Push($item.FullName) }
            elseif (-not $files.Add($item.FullName)) { throw 'Ambiguous source filename.' }
        }
    }
    $tree = [Security.Cryptography.SHA256]::Create()
    $file = [Security.Cryptography.SHA256]::Create()
    try {
        foreach ($entry in $Inventory.files) {
            $relative = [string]$entry.path
            if ($relative -match '(^/|[:\\\x00-\x1f]|(^|/)\.{1,2}(/|$)|//|[. ](/|$))' -or
                $relative -eq '' -or $entry.mode -notin @('100644','100755')) {
                throw 'Invalid source path or file mode.'
            }
            $path = [IO.Path]::GetFullPath([IO.Path]::Combine($Root, $relative))
            if (-not $files.Remove($path)) { throw 'Missing or duplicate source file.' }
            $length = [IO.FileInfo]::new($path).Length
            if ($length -ne $entry.size -or $length -gt 128MB) { throw 'Source size mismatch.' }
            $data = [IO.File]::ReadAllBytes($path)
            if ((Convert-HexDigest ($file.ComputeHash($data))) -cne $entry.sha256) { throw 'Source file digest mismatch.' }
            $prefix = [Text.Encoding]::UTF8.GetBytes($relative + [char]0 + $entry.mode + [char]0 + [string]$length + [char]0)
            [void]$tree.TransformBlock($prefix, 0, $prefix.Length, $prefix, 0)
            if ($data.Length -gt 0) { [void]$tree.TransformBlock($data, 0, $data.Length, $data, 0) }
        }
        if ($files.Count -ne 0) { throw 'Unexpected source files. Extract again to an empty directory.' }
        [void]$tree.TransformFinalBlock([byte[]]::new(0), 0, 0)
        if ((Convert-HexDigest $tree.Hash) -cne $Expected) { throw 'Source tree digest mismatch.' }
    } finally {
        $tree.Dispose()
        $file.Dispose()
    }
}

$SourceTreeSha256 = $SourceTreeSha256.ToLowerInvariant()
$SourceCommit = $SourceCommit.ToLowerInvariant()
$BundleRoot = Get-LocalInput $BundleRoot
$source = Get-LocalInput (Join-Path $BundleRoot 'source')
$inventoryFile = Get-LocalInput (Join-Path $BundleRoot 'source-inventory.json')
$archiveStatus = 'not_checked'
if ($ArchivePath -or $ArchiveSha256) {
    if (-not $ArchivePath -or -not $ArchiveSha256) { throw 'Supply both -ArchivePath and -ArchiveSha256.' }
    $archive = Get-LocalInput $ArchivePath
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash -ne $ArchiveSha256) { throw 'Archive digest mismatch.' }
    $archiveStatus = 'verified'
}
$inventoryBytes = [IO.File]::ReadAllBytes($inventoryFile)
$hasher = [Security.Cryptography.SHA256]::Create()
try { $inventorySha256 = Convert-HexDigest ($hasher.ComputeHash($inventoryBytes)) } finally { $hasher.Dispose() }
$manifest = [Text.Encoding]::UTF8.GetString($inventoryBytes) | ConvertFrom-Json
if ($manifest.schema -ne 1 -or $manifest.product -cne 'Meldow' -or
    $manifest.built_commit -cne $SourceCommit -or $manifest.source_tree_sha256 -cne $SourceTreeSha256) {
    throw 'Wrong manifest, commit or source digest.'
}
Test-SourceInventory $source $manifest $SourceTreeSha256
$identity = [IO.File]::ReadAllText((Join-Path $source 'packaging\identity.json'), [Text.Encoding]::UTF8) | ConvertFrom-Json
if ($identity.name -cne 'Meldow' -or $identity.bundle_id -cne 'app.meldow.workspace' -or $identity.version -cne $manifest.version) {
    throw 'The source is not the independent Meldow Workspace product.'
}

$windowsBuild = Read-VersionValue 'SOFTWARE\Microsoft\Windows NT\CurrentVersion' 'CurrentBuildNumber'
$webview = Read-VersionValue 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' 'pv' 'Registry32'
$legacyVersion = $null
if ($env:LOCALAPPDATA) {
    $legacy = Join-Path $env:LOCALAPPDATA 'Programs\Meldow\Meldow.exe'
    if ([IO.File]::Exists($legacy)) {
        $version = [Diagnostics.FileVersionInfo]::GetVersionInfo($legacy).ProductVersion
        if ($version -match '^[0-9][0-9a-zA-Z.+-]{0,63}$') { $legacyVersion = $version }
    }
}
$tools = [ordered]@{}
foreach ($tool in @('python.exe','node.exe','npm.cmd','cargo-about.exe','cmake.exe','cl.exe','dumpbin.exe',
                    'link.exe','rc.exe','dotnet.exe','powershell.exe','tar.exe')) {
    $tools[$tool] = $null -ne (Get-ToolPath $tool)
}
$rustHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
$rustBin = Join-Path $rustHome 'toolchains\1.99.0-x86_64-pc-windows-msvc\bin'
if (-not [IO.File]::Exists((Join-Path $rustBin 'rustc.exe'))) {
    $installedRust = Get-ToolPath 'rustc.exe'
    if ($installedRust) { $rustBin = Split-Path -Parent $installedRust }
}
$tools['RustMSVC'] = [IO.File]::Exists((Join-Path $rustBin 'rustc.exe')) -and
    [IO.File]::Exists((Join-Path $rustBin 'cargo.exe')) -and
    [IO.Directory]::Exists((Join-Path $rustBin '..\lib\rustlib\x86_64-pc-windows-msvc\lib'))
$missing = @($tools.Keys | Where-Object { -not $tools[$_] })
$summary = [ordered]@{
    mode = 'offline_preflight'
    source = [ordered]@{ product = 'Meldow'; version = $identity.version; commit = $SourceCommit
        tree_sha256 = $SourceTreeSha256; files = $manifest.files.Count; verified = $true; archive_digest = $archiveStatus }
    system = [ordered]@{ windows_build = $windowsBuild; x64 = $true
        supported = ([int]$windowsBuild -ge [int]$identity.minimumWindowsBuild)
        machine_webview2 = $webview; webview_available = [bool]($webview -and $webview -ne '0.0.0.0') }
    installed_versions = [ordered]@{
        meldow_workspace = Read-VersionValue 'SOFTWARE\MeldowWorkspace' 'DisplayVersion'
        oink = Read-VersionValue 'SOFTWARE\Oink' 'DisplayVersion'
        earlier_meldow = $legacyVersion
    }
    missing_build_tools = $missing
    exact_tool_versions = 'checked_only_when_building'
    msi = 'not_built'; authenticode = 'not_checked'; permissions = 'not_changed'; physical_acceptance = 'not_run'
}
$summary | ConvertTo-Json -Depth 5
if (-not $Build) { return }
if ($OutputRoot -notmatch '^[A-Za-z]:[\\/]' -or $OutputRoot.Substring(2).Contains(':')) {
    throw 'A new absolute output path on a local drive is required.'
}
# A trailing separator names the new directory, not its parent. Only the
# existing parent may be inspected before the isolated builder creates it.
$OutputRoot = $OutputRoot.TrimEnd([char[]]@('\', '/'))
if ($OutputRoot.Length -le 3) { throw 'Choose a new subdirectory, not the root of a drive.' }
$parentPath = [IO.Path]::GetDirectoryName($OutputRoot)
if ([string]::IsNullOrEmpty($parentPath)) { throw 'A parent directory is required.' }
$outputParent = Get-LocalInput $parentPath
$outputDrive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($outputParent))
if ($outputDrive.DriveFormat -ne 'NTFS') {
    throw 'Build output requires a local NTFS volume for installer tests. No output directory was created.'
}
if ($missing.Count -or -not $summary.system.supported) { throw 'Build prerequisites are missing.' }
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run the local build without elevation.' }
$python = Get-ToolPath 'python.exe'
$builder = Join-Path $PSScriptRoot 'build_windows.py'
& $python -I -B -S $builder --bundle $BundleRoot --inventory-sha256 $inventorySha256 --tree $SourceTreeSha256 --commit $SourceCommit --rust-bin $rustBin --output $OutputRoot --build $BuildNumber
if ($LASTEXITCODE -ne 0) { throw 'Meldow local build failed. Review the local report if one was created.' }
