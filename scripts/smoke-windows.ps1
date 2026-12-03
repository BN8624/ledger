param([Parameter(Mandatory = $true)][string] $Package)

$ErrorActionPreference = 'Stop'
$checkRoot = Join-Path $env:RUNNER_TEMP 'ledger-package-check'
$appDir = Join-Path $checkRoot 'app'
$env:LEDGER_WEBVIEW_DATA = Join-Path $checkRoot 'profile'
$env:LEDGER_DESKTOP_STATUS = Join-Path $checkRoot 'desktop.log'
$debugListener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
$debugListener.Start()
$debugPort = $debugListener.LocalEndpoint.Port
$debugListener.Stop()
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-address=127.0.0.1 --remote-debugging-port=$debugPort"
New-Item -ItemType Directory -Path $checkRoot -Force | Out-Null
Expand-Archive -LiteralPath $Package -DestinationPath $appDir
$app = Join-Path $appDir 'ledger-review.exe'
if (!(Test-Path $app) -or @(Get-ChildItem $appDir -Filter '*.exe').Count -ne 1) {
    throw 'The ZIP should contain the runnable app.'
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
        throw "Unpacked app did not load its desktop UI (window=$($process.MainWindowHandle), title=$($process.MainWindowTitle))."
    }
    $address = ($trace | Where-Object { $_ -like 'interface address: *' } | Select-Object -First 1)
    $url = $address -replace '^interface address: ', ''
    if ($url -notmatch '^http://127\.0\.0\.1:\d+/$' -or (Invoke-WebRequest $url -TimeoutSec 5).Content -notlike '*거래처 원장 대조*') {
        throw 'Desktop app did not serve its user interface.'
    }
    Write-Host 'Unpacked app opened its own Windows window and loaded the interface.'
    python scripts/smoke.py $url $checkRoot "http://127.0.0.1:$debugPort"
    if ($LASTEXITCODE -ne 0) { throw 'Unpacked app output checks failed.' }
} finally {
    if (Test-Path $env:LEDGER_DESKTOP_STATUS) { Get-Content $env:LEDGER_DESKTOP_STATUS }
    if (!$process.HasExited) {
        Stop-Process -Id $process.Id -Force
        $process.WaitForExit()
    }
}
