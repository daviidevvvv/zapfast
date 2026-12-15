param(
    [Parameter(Mandatory=$true)][int]$TargetPid,
    [Parameter(Mandatory=$true)][string]$TargetExe,
    [Parameter(Mandatory=$true)][string]$SourceExe,
    [Parameter(Mandatory=$true)][string]$BackupExe,
    [Parameter(Mandatory=$true)][string]$ExpectedSha256
)
$ErrorActionPreference = 'Stop'
function Get-Hash([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
}
# All three paths are adjacent to the existing executable, on its volume.
# File.Replace atomically swaps the candidate and preserves the original.
function Replace-Verified([string]$Target, [string]$Source, [string]$Backup, [string]$Expected) {
    if (!(Test-Path -LiteralPath $Target -PathType Leaf)) { throw 'Target executable missing' }
    if (!(Test-Path -LiteralPath $Source -PathType Leaf)) { throw 'Candidate missing' }
    if (Test-Path -LiteralPath $Backup) { throw 'Backup already exists' }
    if ((Get-Hash $Source) -ne $Expected) { throw 'Candidate checksum mismatch' }
    $original = Get-Hash $Target
    [System.IO.File]::Replace($Source, $Target, $Backup, $false)
    if ((Get-Hash $Backup) -ne $original -or (Get-Hash $Target) -ne $Expected) {
        throw 'Replacement checksum mismatch'
    }
}
# Dot-sourcing makes the exact replacement routine available to fixture tests.
if ($MyInvocation.InvocationName -eq '.') { return }
$log = "$PSCommandPath.log"
$originalHash = $null
$started = $null
try {
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline) {
        if (!(Get-Process -Id $TargetPid -ErrorAction SilentlyContinue)) { break }
        Start-Sleep -Milliseconds 150
    }
    if (Get-Process -Id $TargetPid -ErrorAction SilentlyContinue) {
        throw 'Original process has not exited; update aborted'
    }
    if (Test-Path -LiteralPath $BackupExe) { throw 'Backup already exists' }
    $originalHash = Get-Hash $TargetExe
    Replace-Verified $TargetExe $SourceExe $BackupExe $ExpectedSha256
    $started = Start-Process -FilePath $TargetExe -PassThru
    # A clean exit can still mean single-instance refusal or no usable startup.
    if ($started.WaitForExit(5000)) {
        throw "Updated program exited during startup (code $($started.ExitCode))"
    }
    Add-Content -LiteralPath $log -Value 'Candidate verified and restart requested. Previous executable retained.'
    Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
    exit 0
} catch {
    $reason = $_.Exception.Message
    try {
        # Only restore a backup from this operation, never an unrelated one.
        # Do not replace an executable while the new process is still alive.
        if ($originalHash -and (Test-Path -LiteralPath $BackupExe -PathType Leaf) -and
            (Get-Hash $BackupExe) -eq $originalHash -and (!$started -or $started.HasExited)) {
            if (!(Test-Path -LiteralPath $TargetExe -PathType Leaf) -or (Get-Hash $TargetExe) -ne $originalHash) {
                if (Test-Path -LiteralPath $TargetExe -PathType Leaf) {
                    $restore = "$BackupExe.restore"
                    if (Test-Path -LiteralPath $restore) { throw 'Restore path already exists' }
                    Copy-Item -LiteralPath $BackupExe -Destination $restore
                    Replace-Verified $TargetExe $restore "$BackupExe.failed" $originalHash
                } else {
                    Copy-Item -LiteralPath $BackupExe -Destination $TargetExe
                    if ((Get-Hash $TargetExe) -ne $originalHash) { throw 'Restored checksum mismatch' }
                }
                Add-Content -LiteralPath $log -Value 'Original executable restored; backup retained.'
            }
        }
    } catch {
        Add-Content -LiteralPath $log -Value "Rollback needs manual attention: $($_.Exception.Message)" -ErrorAction SilentlyContinue
    }
    Add-Content -LiteralPath $log -Value "Update aborted: $reason" -ErrorAction SilentlyContinue
    exit 1
}
