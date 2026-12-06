<#
.SYNOPSIS
  Install reind as a per-user Windows scheduled task (runs at logon).

.DESCRIPTION
  reind is a console process, not a Windows service: it does not implement the
  Service Control Manager protocol, so `sc create`/`New-Service` would fail with
  error 1053. A scheduled task is the supported way to keep a user-context
  daemon running on Windows without a service wrapper such as NSSM or WinSW.

  The task runs in the current user's interactive session, which is what the
  managed coding agents need for credentials and filesystem access. It starts
  at logon and restarts on failure.

  Task names are machine-wide, so `reind service install` passes a per-account
  name (`rein-<user>`).

  A Windows update cannot replace a running executable: it moves reind.exe to
  reind.old.exe and then moves the new binary in. If that is interrupted,
  reind.exe is briefly absent, so the task does not run the binary directly:
  its action is a short inline launcher (passed with -Command, never written to
  a shared file). Before replacing a binary, `reind update` rewrites this action
  with -NoStart, so the task can always recover a missing install path. The
  launcher waits up to 30 seconds for the updater's installation lock, then
  repairs the install path itself and starts the daemon, so it works even when
  the binary at that path is an older image without `--recover-only`.

  Usage:
    .\install-scheduled-task.ps1 -Binary "C:\Program Files\rein\reind.exe" `
      -DataDir "$env:LOCALAPPDATA\rein"

  Run without elevation. To keep the daemon running after logout, use a real
  service wrapper instead (the binary must then be launched in a service-aware
  mode), or run the task under a dedicated account with "Run whether user is
  logged on or not".
#>
[CmdletBinding()]
param(
  [string]$Binary = (Join-Path $PSScriptRoot "..\reind.exe"),
  [string]$DataDir = (Join-Path $env:LOCALAPPDATA "rein"),
  [string]$TaskName = "rein",
  # Comma-separated tasks older releases registered: h4rn 1.x's per-account
  # `h4rn-<user>` and the machine-wide `h4rn` before it.
  [string]$LegacyTaskName = "h4rn",
  # Rewrite the action without touching a running daemon (used by `reind update`).
  [switch]$NoStart
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path $Binary)) {
  throw "reind.exe not found at $Binary; pass -Binary with its real path"
}

$Binary = (Resolve-Path $Binary).Path
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

$directory = Split-Path -Parent $Binary
$fileName = [IO.Path]::GetFileName($Binary)
$binaryName = [IO.Path]::GetFileNameWithoutExtension($Binary)
$binaryExt = [IO.Path]::GetExtension($Binary)
$previous = Join-Path $directory ($binaryName + ".previous" + $binaryExt)
$old = Join-Path $directory ($binaryName + ".old" + $binaryExt)
$failed = Join-Path $directory ($binaryName + ".failed" + $binaryExt)
# The same lock file `reind update` takes (see update::update_lock_path).
$lock = Join-Path $directory ($binaryName + ".update" + $binaryExt + ".lock")

# Single-quoted PowerShell literals: a quote is escaped by doubling it.
$quote = { param($value) "'" + $value.Replace("'", "''") + "'" }

# The task action is inline (there is no script file to keep private) and uses
# single-quoted paths, so the only quoting that matters is PowerShell's.
#
# Recovery belongs to the launcher, not to the daemon, so it also works when the
# installed reind.exe is an older image that does not understand
# `--recover-only`. It waits (bounded) for the updater's lock, then repairs the
# install path under that lock, in the same order as startup recovery: a
# moved-aside `.old` (interrupted update) or `.failed` (interrupted rollback) is
# renamed back, and a `.previous` copy is validated (non-empty, and its recorded
# SHA-256 when a sidecar exists) and published through a staging file and a
# rename so a crash cannot leave a truncated reind.exe.
#
# The daemon then runs in a loop: exit code 75 means it replaced its own binary
# for an update asked for from another rein (ADR-085), so the launcher starts
# the new one at once. REIN_SERVICE_LAUNCHER tells the daemon this launcher
# loops; one started by an older launcher does not offer remote updates.
$format = '$b = {0}; $p = {1}; $o = {2}; $x = {3}; $d = {4}; $l = {5}; $f = {6}; ' +
  '$deadline = (Get-Date).AddSeconds(30); $lock = $null; ' +
  'while ($null -eq $lock) {{ ' +
  'try {{ $lock = [IO.File]::Open($l, "OpenOrCreate", "ReadWrite", "None") }} ' +
  'catch [System.IO.IOException] {{ ' +
  'if ((Get-Date) -ge $deadline) {{ throw "another reind update is running (lock: $l)" }} ' +
  'Start-Sleep -Milliseconds 250 ' +
  '}} ' +
  '}} ' +
  'try {{ ' +
  'if (-not (Test-Path -LiteralPath $b)) {{ ' +
  'if (Test-Path -LiteralPath $o) {{ ' +
  'Move-Item -LiteralPath $o -Destination $b -Force ' +
  '}} elseif (Test-Path -LiteralPath $x) {{ ' +
  'Move-Item -LiteralPath $x -Destination $b -Force ' +
  '}} elseif (Test-Path -LiteralPath $p) {{ ' +
  '$ok = ((Get-Item -LiteralPath $p).Length -gt 0); ' +
  'if ($ok -and (Test-Path -LiteralPath ($p + ".sha256"))) {{ ' +
  '$parts = ((Get-Content -LiteralPath ($p + ".sha256") -Raw).Trim() -split "\s+"); ' +
  '$ok = (($parts[0] -eq (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLower()) -and ([int64]$parts[1] -eq (Get-Item -LiteralPath $p).Length)) ' +
  '}}; ' +
  'if (-not $ok) {{ throw "the backup at $p is empty or failed its checksum; leaving it in place. Run reind update or reinstall rein." }}; ' +
  '$t = Join-Path (Split-Path -Parent $b) ($f + ".update-" + $PID + "-0-" + ({{0:x8}} -f (Get-Random -Maximum 2147483647))); ' +
  'Copy-Item -LiteralPath $p -Destination $t -Force; ' +
  'Move-Item -LiteralPath $t -Destination $b -Force ' +
  '}} ' +
  '}} ' +
  '}} finally {{ if ($null -ne $lock) {{ $lock.Dispose() }} }} ' +
  'if (-not (Test-Path -LiteralPath $b)) {{ throw "reind.exe is missing and no usable backup exists" }}; ' +
  '$env:REIN_SERVICE_LAUNCHER = ''restart-loop''; ' +
  'do {{ & $b --data-dir $d serve; $c = $LASTEXITCODE }} while ($c -eq 75); exit $c'
$values = (& $quote $Binary), (& $quote $previous), (& $quote $old), (& $quote $failed), (& $quote $DataDir), (& $quote $lock), (& $quote $fileName)
$command = $format -f $values

$powershell = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
$action = New-ScheduledTaskAction `
  -Execute $powershell `
  -Argument ("-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command " + $command) `
  -WorkingDirectory $directory
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$settings = New-ScheduledTaskSettingsSet `
  -AllowStartIfOnBatteries `
  -DontStopIfGoingOnBatteries `
  -ExecutionTimeLimit ([TimeSpan]::Zero) `
  -RestartCount 3 `
  -RestartInterval (New-TimeSpan -Minutes 1)
$principal = New-ScheduledTaskPrincipal `
  -UserId "$env:USERDOMAIN\$env:USERNAME" `
  -LogonType Interactive `
  -RunLevel Limited

Register-ScheduledTask `
  -TaskName $TaskName `
  -Action $action `
  -Trigger $trigger `
  -Settings $settings `
  -Principal $principal `
  -Description "Local rein daemon: supervises coding-agent harnesses and serves the rein protocol on loopback." `
  -Force | Out-Null

# Older releases registered other task names (h4rn 1.x's `h4rn-<user>`, and a
# machine-wide `h4rn` before that). Migrate them now that this task is
# registered, so only one daemon starts at logon and holds the port.
$legacyNames = @($LegacyTaskName -split ',') |
  ForEach-Object { $_.Trim() } |
  Where-Object { $_ -and $_ -ne $TaskName } |
  Select-Object -Unique
foreach ($legacy in $legacyNames) {
  if (Get-ScheduledTask -TaskName $legacy -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName $legacy -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $legacy -Confirm:$false
    Write-Host "Removed legacy scheduled task $legacy"
  }
}

if ($NoStart) {
  Write-Host "Updated the recovery launcher of scheduled task $TaskName (not started)"
} else {
  Start-ScheduledTask -TaskName $TaskName
  Write-Host "Installed and started scheduled task $TaskName"
}
Write-Host "Data directory: $DataDir"
Write-Host "Check health:   curl.exe http://127.0.0.1:47800/healthz"
