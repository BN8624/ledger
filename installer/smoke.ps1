param([Parameter(Mandatory = $true)][string] $Installer)

$ErrorActionPreference = 'Stop'
$checkRoot = Join-Path $env:RUNNER_TEMP 'ledger-install-check'
$installDir = Join-Path $checkRoot 'install'
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = '--remote-debugging-port=9239 --disable-gpu'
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
    $target = $null
    foreach ($attempt in 1..45) {
        Start-Sleep -Seconds 1
        $process.Refresh()
        if ($process.HasExited) { throw 'Desktop app exited while loading.' }
        try {
            $target = (Invoke-RestMethod 'http://127.0.0.1:9239/json/list' -TimeoutSec 2) |
                Where-Object { $_.url -match '^http://127\.0\.0\.1:\d+/$' } |
                Select-Object -First 1
        } catch {
            # WebView2 is still starting.
        }
        if ($target -and $process.MainWindowHandle -ne 0 -and $process.MainWindowTitle -eq '거래처 원장 대조') { break }
    }
    if (!$target -or $process.MainWindowHandle -eq 0 -or $process.MainWindowTitle -ne '거래처 원장 대조') {
        throw "Installed app did not load its desktop UI (window=$($process.MainWindowHandle), title=$($process.MainWindowTitle), target=$($target.url))."
    }
    if ((Invoke-WebRequest $target.url).Content -notlike '*거래처 원장 대조*') {
        throw 'Desktop app did not serve its user interface.'
    }
    Write-Host 'Installed app opened its own Windows window and loaded the interface.'
    python installer/smoke.py $process.Id $checkRoot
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
