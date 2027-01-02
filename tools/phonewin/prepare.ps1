# Throwaway, for a disposable machine: an installation without the display driver, with the service that starts the backend.
param([Parameter(Mandatory=$true)][string]$Agent)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'only on a disposable machine' }
$dir = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Meldow Test'
if (Test-Path $dir) { throw 'there is an installation already' }
$null = New-Item -ItemType Directory -Path "$dir\maintenance"
Copy-Item -LiteralPath (Join-Path (Split-Path $Agent) 'meldow-service.exe') $dir
Get-ChildItem -LiteralPath (Split-Path $Agent) -Filter *.dll | ForEach-Object { Copy-Item -LiteralPath $_.FullName $dir }
foreach ($name in 'meldow-agent.exe', 'meldow.exe') { Copy-Item -LiteralPath $Agent "$dir\$name" }
& icacls $dir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'rights' }
& icacls "$dir\*" /reset /T | Out-Null
& icacls $dir /setowner '*S-1-5-32-544' /T | Out-Null
& icacls "$dir\maintenance" /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'rights of the maintenance folder' }
foreach ($name in 'meldow.exe', 'meldow-agent.exe') { $null = New-NetFirewallRule -DisplayName "Trial $name" -Direction Inbound -Action Allow -Program "$dir\$name" -Profile Any }
$null = New-Service -Name 'MeldowTestInput' -BinaryPathName "`"$dir\meldow-service.exe`"" -StartupType Manual
Start-Service 'MeldowTestInput'
Start-Sleep -Seconds 2
Write-Host "service: $((Get-Service 'MeldowTestInput').Status)"
exit 0
