# Throwaway, for a disposable machine: puts the agent where its display driver expects it and installs that driver.
# With -First any program stands in for the agent, only to learn early whether the driver can be installed at all.
param([Parameter(Mandatory=$true)][string]$Agent, [switch]$First)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'only on a disposable machine' }
$dir = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Meldow Test'
$zip = "$dir\DisplayDriver\VirtualDisplayDriver-x64.Driver.Only.zip"
if ($First) {
    if (Test-Path $dir) { throw 'there is an installation already' }
    $null = New-Item -ItemType Directory -Path "$dir\DisplayDriver"
    $url = 'https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/26.12.3/VirtualDisplayDriver-x64.Driver.Only.zip'
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zip
    if ((Get-FileHash -LiteralPath $zip).Hash -ne '9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066') { throw 'archive' }
    $extract = Join-Path $env:RUNNER_TEMP 'display-check'
    Expand-Archive -LiteralPath $zip -DestinationPath $extract
    $signature = Get-AuthenticodeSignature (Join-Path $extract 'MttVDD.cat')
    $leaf = $signature.SignerCertificate
    if ($signature.Status -ne 'Valid' -or $leaf.Thumbprint -ne '3CF8CF26D8BA266C3A483AB7D26D4A818E317D76') { throw 'catalog' }
    # Without this Windows would ask whether the publisher is trusted.
    $store = [Security.Cryptography.X509Certificates.X509Store]::new('TrustedPublisher','LocalMachine')
    $store.Open('ReadWrite')
    $store.Add($leaf)
    $store.Close()
} else {
    Copy-Item -LiteralPath (Join-Path (Split-Path $Agent) 'meldow-service.exe') $dir
    $null = New-Item -ItemType Directory -Path "$dir\maintenance"
    Get-ChildItem -LiteralPath (Split-Path $Agent) -Filter *.dll | ForEach-Object { Write-Host "library $($_.Name)"; Copy-Item -LiteralPath $_.FullName $dir }
}
Copy-Item -LiteralPath $Agent "$dir\meldow-agent.exe" -Force
Copy-Item -LiteralPath $Agent "$dir\meldow.exe" -Force
function Own([string]$path) {
    & icacls $path /setowner '*S-1-5-32-544' /T | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "owner of $path" }
}
# As the installer leaves it: only administrators and the system may write there. Windows gives the account that
# makes a folder there every right to it, and the driver script refuses that.
& icacls $dir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'rights' }
& icacls "$dir\*" /reset /T | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'rights of the files' }
Own $dir
# The same script as the agent runs, but it says where it stops.
function Tell([string]$verb) {
    $source = Get-Content -Raw -LiteralPath "$env:GITHUB_WORKSPACE\packaging\windows\DisplayDriver.ps1"
    $source = $source.Replace("    'error'", '    "line $($_.InvocationInfo.ScriptLineNumber): $($_.Exception.Message)"; "$($_.ScriptStackTrace)"')
    $source = $source.Replace("throw 'PnP failed'", 'throw "PnP failed: $($process.ExitCode) $($output.Result) $($errors.Result)"')
    $source = $source.Replace("throw 'Unprotected path'", 'throw "Unprotected path: $path $($rule.IdentityReference) $($rule.FileSystemRights)"')
    $source = $source.Replace("throw 'Unexpected owner'", 'throw "Unexpected owner: $path $($acl.Owner)"')
    $source = $source -replace 'exit [0-9]+', 'return'
    $Action = $verb; $InstallDir = $dir; $Cleanup = $false
    $SettingsXml = '<vdd_settings><monitors><count>1</count></monitors></vdd_settings>'
    $script:said = @(& ([Scriptblock]::Create($source)))
    $script:said | ForEach-Object { Write-Host "   $verb`: $_" }
    # The files of an elevated person belong to the administrators. The account of this machine keeps them itself.
    if (Test-Path 'C:\VirtualDisplayDriver') { Own 'C:\VirtualDisplayDriver' }
}
if ($First) {
    Tell 'status'
    Tell 'install'
} else {
    & "$dir\meldow-agent.exe" display-driver install
    $code = $LASTEXITCODE
    Write-Host "driver installed: $code"
    if (Test-Path 'C:\VirtualDisplayDriver') { Own 'C:\VirtualDisplayDriver' }
    if ($code) { Tell 'install' }
}
Tell 'status'
if ($script:said[-1] -ne 'installed') { exit 1 }
if (-not $First) {
    # Only the service of an installation may start the backend, with the rights to reach every window.
    & icacls "$dir\maintenance" /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'rights of the maintenance folder' }
    foreach ($name in 'meldow.exe', 'meldow-agent.exe') {
        $null = New-NetFirewallRule -DisplayName "Trial $name" -Direction Inbound -Action Allow -Program "$dir\$name" -Profile Any
    }
    $null = New-Service -Name 'MeldowTestInput' -BinaryPathName "`"$dir\meldow-service.exe`"" -StartupType Manual
    Start-Service 'MeldowTestInput'
    Start-Sleep -Seconds 2
    & sc.exe qc MeldowTestInput
    Write-Host "service: $((Get-Service 'MeldowTestInput').Status)"
    Get-Process -Name 'meldow*' -ErrorAction SilentlyContinue | Format-Table -AutoSize Id, ProcessName, SessionId
}
exit 0
