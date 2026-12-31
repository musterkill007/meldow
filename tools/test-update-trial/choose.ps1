param([Parameter(Mandatory = $true)][ValidateSet('download', 'install')][string]$Action)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    $env:GITHUB_REPOSITORY -ne 'musterkill007/meldow') { throw 'An isolated desktop is required.' }
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$caption = if ($Action -eq 'download') { 'Download update' } else { 'Restart to update' }
$element = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]::Descendants
$button = [System.Windows.Automation.PropertyCondition]::new(
    $element::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
function Invoke-VisibleButton($Root, [string]$Name) {
    $label = [System.Windows.Automation.PropertyCondition]::new($element::NameProperty, $Name)
    $condition = [System.Windows.Automation.AndCondition]::new($button, $label)
    $target = $Root.FindFirst($scope, $condition)
    if ($null -eq $target -or $target.Current.IsOffscreen -or !$target.Current.IsEnabled) { return $false }
    $pattern = $target.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
    $pattern.Invoke()
    return $true
}
$path = Join-Path $env:ProgramFiles 'Meldow Test\meldow.exe'
$next = 0
$skipped = $false
for ($attempt = 0; $attempt -lt 16; $attempt++) {
    Start-Sleep -Milliseconds 500
    $windows = Get-Process -Name meldow -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $path -and $_.MainWindowHandle -ne 0 }
    foreach ($window in $windows) {
        $root = $element::FromHandle($window.MainWindowHandle)
        if (Invoke-VisibleButton $root $caption) { exit 0 }
        # On first launch, keep the defaults and skip pairing on the blank VM.
        # The update dialog only appears after the welcome overlay is gone.
        if ($Action -eq 'download' -and !$skipped) {
            if (Invoke-VisibleButton $root 'Skip and connect later') { $skipped = $true }
            elseif ($next -lt 2 -and (Invoke-VisibleButton $root 'Next')) { $next++ }
        }
    }
}
exit 3
