param([Parameter(Mandatory = $true)][string] $Installer)

$ErrorActionPreference = 'Stop'
$checkRoot = Join-Path $env:RUNNER_TEMP 'ledger-install-check'
$installDir = Join-Path $checkRoot 'install'
# Isolate the profile from developer and other CI runs.
$env:LEDGER_WEBVIEW_DATA = Join-Path $checkRoot 'profile'
$env:LEDGER_DESKTOP_STATUS = Join-Path $checkRoot 'desktop.log'
New-Item -ItemType Directory -Path $checkRoot -Force | Out-Null
$setup = Start-Process -FilePath $Installer -ArgumentList @(
    '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/DIR=`"$installDir`""
) -Wait -PassThru
if ($setup.ExitCode -ne 0) { throw "Installer failed ($($setup.ExitCode))." }
$app = Join-Path $installDir 'ledger-review.exe'
$uninstaller = Join-Path $installDir 'unins000.exe'
$shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\거래처 원장 대조.lnk'
if (!(Test-Path $app) -or !(Test-Path $shortcut)) {
    throw 'Executable or Start Menu shortcut is missing.'
}
$process = Start-Process -FilePath $app -PassThru
try {
    $trace = @()
    foreach ($attempt in 1..45) {
        Start-Sleep -Seconds 1
        $process.Refresh()
        if ($process.HasExited) { throw 'Desktop app exited while loading.' }
        if (Test-Path $env:LEDGER_DESKTOP_STATUS) { $trace = Get-Content $env:LEDGER_DESKTOP_STATUS }
        if ($trace -contains 'loaded interface' -and $process.MainWindowHandle -ne 0 -and $process.MainWindowTitle -eq '거래처 원장 대조') { break }
    }
    if ($trace -notcontains 'loaded interface' -or $process.MainWindowHandle -eq 0 -or $process.MainWindowTitle -ne '거래처 원장 대조') {
        throw "Installed app did not load its desktop UI (window=$($process.MainWindowHandle), title=$($process.MainWindowTitle))."
    }
    $address = ($trace | Where-Object { $_ -like 'interface address: *' } | Select-Object -First 1)
    $url = $address -replace '^interface address: ', ''
    if ($url -notmatch '^http://127\.0\.0\.1:\d+/$' -or (Invoke-WebRequest $url -TimeoutSec 5).Content -notlike '*거래처 원장 대조*') {
        throw 'Desktop app did not serve its user interface.'
    }
    Write-Host 'Installed app opened its own Windows window and loaded the interface.'
    python installer/smoke.py $url $checkRoot
    if ($LASTEXITCODE -ne 0) { throw 'Installed app output checks failed.' }
} finally {
    if (Test-Path $env:LEDGER_DESKTOP_STATUS) { Get-Content $env:LEDGER_DESKTOP_STATUS }
    if (!$process.HasExited) {
        Stop-Process -Id $process.Id -Force
        $process.WaitForExit()
    }
    $uninstall = Start-Process -FilePath $uninstaller -ArgumentList @(
        '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
    ) -Wait -PassThru
    if ($uninstall.ExitCode -ne 0 -or (Test-Path $app) -or (Test-Path $shortcut)) {
        throw 'Uninstall did not remove the app and Start Menu shortcut.'
    }
}
