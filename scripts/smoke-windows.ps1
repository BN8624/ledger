param([Parameter(Mandatory = $true)][string] $Package)

$ErrorActionPreference = 'Stop'
$checkRoot = Join-Path $env:RUNNER_TEMP 'ledger-package-check'
$appDir = Join-Path $checkRoot 'app'
$env:LEDGER_WEBVIEW_DATA = Join-Path $checkRoot 'profile'
$env:LEDGER_DESKTOP_STATUS = Join-Path $checkRoot 'desktop.log'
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
    # The window must load its interface through the in-process protocol, never a network port.
    foreach ($request in 'GET / 200', 'GET /app.css 200', 'GET /app.js 200') {
        if ($trace -notcontains $request) { throw "The app window did not load its interface ($request missing)." }
    }
    $listening = @(Get-NetTCPConnection -OwningProcess $process.Id -State Listen -ErrorAction SilentlyContinue)
    if ($listening.Count -ne 0) {
        throw "The app opened a network port: $($listening.LocalAddress):$($listening.LocalPort)"
    }
    Write-Host 'Unpacked app opened its own Windows window and loaded the interface without a network port.'
    python scripts/smoke.py ($process.MainWindowHandle.ToInt64())
    if ($LASTEXITCODE -ne 0) { throw 'Unpacked app window checks failed.' }
} finally {
    if (Test-Path $env:LEDGER_DESKTOP_STATUS) { Get-Content $env:LEDGER_DESKTOP_STATUS }
    if (!$process.HasExited) {
        Stop-Process -Id $process.Id -Force
        $process.WaitForExit()
    }
}
