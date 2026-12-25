param([string]$BuildDir = (Join-Path $PSScriptRoot '..\target\debug'))
$ErrorActionPreference = 'Stop'
$taskBuild = (Resolve-Path -LiteralPath $BuildDir).Path
$taskCli = Join-Path $taskBuild 'ferrux.exe'
$taskDaemon = Join-Path $taskBuild 'ferrux-daemon.exe'
if (!(Test-Path -LiteralPath $taskCli) -or !(Test-Path -LiteralPath $taskDaemon)) {
    throw 'Build both binaries with cargo build --workspace --locked first.'
}
$taskPreviousPipe = $env:FERRUX_PIPE_NAME
$taskPreviousSession = $env:FERRUX_SESSION_DIR
$taskPreviousConfig = $env:FERRUX_CONFIG
$taskTemporary = Join-Path ([IO.Path]::GetTempPath()) ('ferrux-agent-smoke-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $taskTemporary | Out-Null
$env:FERRUX_PIPE_NAME = '\\.\pipe\ferrux-smoke-' + [guid]::NewGuid().ToString('N')
$env:FERRUX_SESSION_DIR = $taskTemporary
$taskProcess = $null
$taskPane = $null
# Windows PowerShell prefixes piped stdin with a BOM on UTF-8 consoles, which
# cmd.exe would treat as part of the first command.
$taskPreviousEncoding = [Console]::InputEncoding
[Console]::InputEncoding = New-Object Text.UTF8Encoding $false
function Invoke-AgentCli {
    param([string[]]$CliArgs, [int]$ExpectedExit = 0)
    $taskRaw = & $taskCli @CliArgs --json --no-start
    $taskExit = $LASTEXITCODE
    $taskDocument = ($taskRaw -join "`n") | ConvertFrom-Json
    if ($taskExit -ne $ExpectedExit) { throw "Expected exit $ExpectedExit, got ${taskExit}: $taskRaw" }
    if ($taskDocument.schema_version -ne 1) { throw 'Missing schema version.' }
    return $taskDocument
}
try {
    $taskProcess = Start-Process -FilePath $taskDaemon -WorkingDirectory $taskTemporary -WindowStyle Hidden -PassThru
    $taskReadyBy = [DateTime]::UtcNow.AddSeconds(10)
    do {
        $taskRaw = & $taskCli daemon status --json --no-start --timeout 500ms
        $taskExit = $LASTEXITCODE
        if ($taskExit -eq 0) { break }
        if ($taskProcess.HasExited) { throw 'Isolated daemon exited during startup.' }
        Start-Sleep -Milliseconds 50
    } while ([DateTime]::UtcNow -lt $taskReadyBy)
    if ($taskExit -ne 0) { throw "Daemon did not become ready: $taskRaw" }
    $taskStatus = Invoke-AgentCli -CliArgs @('doctor')
    if (!$taskStatus.data.connected -or $taskStatus.data.protocol_version -ne 5) { throw 'Invalid daemon handshake.' }
    $taskCreated = Invoke-AgentCli -CliArgs @('pane', 'create', '--shell', 'cmd.exe', '--arg', '/d', '--arg', '/q')
    $taskPane = $taskCreated.data.reference
    $taskList = Invoke-AgentCli -CliArgs @('pane', 'list')
    if (@($taskList.data.panes | Where-Object reference -eq $taskPane).Count -ne 1) { throw 'Created pane missing.' }
    $taskPreview = Invoke-AgentCli -CliArgs @('pane', 'kill', $taskPane, '--dry-run')
    if ($taskPreview.data.killed -or !$taskPreview.data.dry_run) { throw 'Preview changed state.' }
    $taskBefore = Invoke-AgentCli -CliArgs @('pane', 'capture', $taskPane)
    $taskEnsureArgs = @('pane', 'ensure', '--name', 'smoke-worker', '--shell', 'cmd.exe', '--arg', '/d', '--arg', '/q')
    $taskEnsured = Invoke-AgentCli -CliArgs $taskEnsureArgs
    try {
        $taskReused = Invoke-AgentCli -CliArgs $taskEnsureArgs
        if (!$taskEnsured.data.changed -or $taskReused.data.changed -or $taskReused.data.reference -ne $taskEnsured.data.reference) {
            throw 'Ensure did not reuse the same pane.'
        }
    } finally {
        $null = Invoke-AgentCli -CliArgs @('pane', 'kill', $taskEnsured.data.reference, '--yes')
    }
    $taskKey = $taskStatus.data.instance_id + '/smoke-write'
    foreach ($taskAttempt in 0..1) {
        $taskWriteRaw = 'echo ferrux_phase2_%RANDOM%' | & $taskCli pane write $taskPane --stdin --mode paste --request-id $taskKey --json --no-start
        if ($LASTEXITCODE -ne 0) { throw "Write failed: $taskWriteRaw" }
        $taskWrite = $taskWriteRaw | ConvertFrom-Json
        if ($taskWrite.data.deduplicated -ne ($taskAttempt -eq 1)) { throw 'Wrong deduplication receipt.' }
    }
    $taskCaptureBy = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $taskCapture = Invoke-AgentCli -CliArgs @('pane', 'capture', $taskPane, '--max-bytes', '65536')
        if ($taskCapture.data.text -match '(?m)^ferrux_phase2_\d+\s*$') { break }
        Start-Sleep -Milliseconds 50
    } while ([DateTime]::UtcNow -lt $taskCaptureBy)
    if ($taskCapture.data.text -notmatch '(?m)^ferrux_phase2_\d+\s*$') { throw "Executed marker not captured: $($taskCapture.data.text)" }
    $taskFrames = @(& $taskCli pane events $taskPane --since $taskBefore.data.event_cursor --max-events 1 --timeout 3s | ForEach-Object { ConvertFrom-Json $_ })
    if ($LASTEXITCODE -ne 0 -or $taskFrames.Count -ne 2 -or $taskFrames[0].data.event.type -ne 'output_changed' -or $taskFrames[1].data.reason -ne 'limit') {
        throw 'Expected one output event followed by a limit record.'
    }
    $taskEnd = & $taskCli pane events $taskPane --since $taskCapture.data.event_cursor --timeout 100ms | ForEach-Object { ConvertFrom-Json $_ }
    if ($LASTEXITCODE -ne 0 -or @($taskEnd)[-1].data.reason -ne 'timeout') {
        throw 'Expected a timeout end record.'
    }
    $taskExitWrite = 'exit 7' | & $taskCli pane write $taskPane --stdin --mode paste --json --no-start
    if ($LASTEXITCODE -ne 0) { throw "Exit input failed: $taskExitWrite" }
    $taskExitFrames = @(& $taskCli pane events $taskPane --since $taskCapture.data.event_cursor --timeout 4s | ForEach-Object { ConvertFrom-Json $_ })
    $taskExited = @($taskExitFrames | Where-Object { $_.data.event.type -eq 'process_exited' })
    if ($LASTEXITCODE -ne 0 -or $taskExited.Count -ne 1 -or $taskExited[0].data.event.exit_code -ne 7 -or $taskExitFrames[-1].data.reason -ne 'process_exited') {
        throw 'Expected the actual child exit code and a process_exited end record.'
    }
    $taskBadGeneration = $taskStatus.data.instance_id + '/' + $taskCreated.data.id + '/999'
    $taskStale = Invoke-AgentCli -CliArgs @('pane', 'inspect', $taskBadGeneration) -ExpectedExit 5
    if ($taskStale.error.code -ne 'conflict') { throw 'Stale generation was accepted.' }
    $taskMissing = Invoke-AgentCli -CliArgs @('pane', 'kill', ($taskStatus.data.instance_id + '/18446744073709551615/1'), '--yes') -ExpectedExit 3
    if ($taskMissing.error.code -ne 'not_found') { throw 'Wrong missing-pane error.' }
    $taskKilled = Invoke-AgentCli -CliArgs @('pane', 'kill', [string]$taskPane, '--yes')
    if (!$taskKilled.data.killed) { throw 'Kill not acknowledged.' }
    $taskPane = $null
    # An unapproved manifest must not run; approval must cover only that text.
    $taskHeld = Invoke-AgentCli -CliArgs @('pane', 'create', '--shell', 'cmd.exe')
    $taskRefused = Invoke-AgentCli -CliArgs @('daemon', 'stop') -ExpectedExit 5
    if ($taskRefused.error.code -ne 'conflict') { throw 'Daemon stopped with a running pane.' }
    $null = Invoke-AgentCli -CliArgs @('daemon', 'stop', '--yes')
    if (!$taskProcess.WaitForExit(5000)) { throw 'Daemon did not exit after stop.' }
    $env:FERRUX_CONFIG = Join-Path $taskTemporary 'config.toml'
    $taskManifest = Join-Path $taskTemporary 'ferrux.json'
    [IO.File]::WriteAllText($taskManifest, '{"panes":[{"shell":"cmd.exe"}]}')
    foreach ($taskExpected in 0, 1) {
        if ($taskExpected) {
            Push-Location $taskTemporary
            try { $null = Invoke-AgentCli -CliArgs @('trust') } finally { Pop-Location }
        }
        $taskProcess = Start-Process -FilePath $taskDaemon -WorkingDirectory $taskTemporary -WindowStyle Hidden -PassThru
        $taskReadyBy = [DateTime]::UtcNow.AddSeconds(10)
        do {
            Start-Sleep -Milliseconds 100
            $null = & $taskCli daemon status --json --no-start --timeout 500ms
        } while ($LASTEXITCODE -ne 0 -and [DateTime]::UtcNow -lt $taskReadyBy)
        Start-Sleep -Milliseconds 500
        $taskCount = @((Invoke-AgentCli -CliArgs @('pane', 'list')).data.panes).Count
        if ($taskCount -ne $taskExpected) { throw "Expected $taskExpected manifest pane(s), got $taskCount." }
        $null = Invoke-AgentCli -CliArgs @('daemon', 'stop', '--yes')
        if (!$taskProcess.WaitForExit(5000)) { throw 'Daemon did not exit after stop.' }
    }
    Write-Output 'Agent CLI Windows smoke passed: create, ensure, list, preview, write/capture, events, deduplication, stale reference, typed error, kill, daemon stop, manifest trust.'
} finally {
    if ($null -ne $taskPane) { & $taskCli pane kill $taskPane --yes --json --no-start --timeout 2s | Out-Null }
    if ($null -ne $taskProcess -and !$taskProcess.HasExited) { $taskProcess.Kill(); $taskProcess.WaitForExit() }
    [Console]::InputEncoding = $taskPreviousEncoding
    $env:FERRUX_PIPE_NAME = $taskPreviousPipe
    $env:FERRUX_SESSION_DIR = $taskPreviousSession
    $env:FERRUX_CONFIG = $taskPreviousConfig
    foreach ($taskFile in 'ferrux.json', 'trusted.toml') {
        Remove-Item -LiteralPath (Join-Path $taskTemporary $taskFile) -ErrorAction SilentlyContinue
    }
    # Only this empty test directory is removed; no recursive deletion.
    Remove-Item -LiteralPath $taskTemporary
}
