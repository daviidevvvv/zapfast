param(
    [Parameter(Mandatory=$true)][string]$Root,
    [Parameter(Mandatory=$true)][string]$Helper
)
$ErrorActionPreference='Stop'
$dir=Join-Path $Root ('updater-fixture-'+[guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $dir | Out-Null
function Hash([string]$path) { (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash }
function Assert([bool]$ok,[string]$name) { if(!$ok){throw "FAILED $name"}; Write-Output "PASS $name" }
try {
    $old=Join-Path $dir 'old.exe'
    $ok=Join-Path $dir 'ok.exe'
    $bad=Join-Path $dir 'bad.exe'
    $clean=Join-Path $dir 'clean.exe'
    Add-Type -TypeDefinition 'public class StableFixture { public static int Main(){return 0;} }' -OutputAssembly $old -OutputType ConsoleApplication
    Add-Type -TypeDefinition 'public class UpdatedFixture { public static int Main(){System.Threading.Thread.Sleep(8000); return 0;} }' -OutputAssembly $ok -OutputType ConsoleApplication
    Add-Type -TypeDefinition 'public class FailingFixture { public static int Main(){return 7;} }' -OutputAssembly $bad -OutputType ConsoleApplication
    Add-Type -TypeDefinition 'public class CleanExitFixture { public static int Main(){return 0;} }' -OutputAssembly $clean -OutputType ConsoleApplication
    $deadPid=2147483647
    if(Get-Process -Id $deadPid -ErrorAction SilentlyContinue){throw 'Fixture PID in use'}
    foreach($case in @('ok','bad','clean','hash')){
        $folder=Join-Path $dir $case
        New-Item -ItemType Directory $folder | Out-Null
        $target=Join-Path $folder 'zapfast.exe'
        $source=Join-Path $folder 'zapfast.new'
        $backup=Join-Path $folder 'zapfast.bak'
        $script=Join-Path $folder 'helper.ps1'
        Copy-Item $old $target
        Copy-Item $(if($case -eq 'bad'){$bad}elseif($case -eq 'clean'){$clean}else{$ok}) $source
        Copy-Item $helper $script
        $expected=if($case -eq 'hash'){'0'*64}else{Hash $source}
        $proc=Start-Process powershell.exe -ArgumentList "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$script`" -TargetPid $deadPid -TargetExe `"$target`" -SourceExe `"$source`" -BackupExe `"$backup`" -ExpectedSha256 $expected" -PassThru -Wait -WindowStyle Hidden
        if($case -eq 'ok'){
            Assert ($proc.ExitCode -eq 0 -and (Hash $target) -eq (Hash $ok) -and (Hash $backup) -eq (Hash $old)) 'actual helper: validated replacement and retained backup'
        } elseif($case -eq 'bad'){
            Assert ($proc.ExitCode -eq 1 -and (Hash $target) -eq (Hash $old) -and (Hash $backup) -eq (Hash $old) -and (Hash "$backup.failed") -eq (Hash $bad)) 'actual helper: failing startup restores old executable and preserves evidence'
        } elseif($case -eq 'clean'){
            Assert ($proc.ExitCode -eq 1 -and (Hash $target) -eq (Hash $old) -and (Hash $backup) -eq (Hash $old) -and (Hash "$backup.failed") -eq (Hash $clean)) 'actual helper: immediate clean exit also rolls back'
        } else {
            Assert ($proc.ExitCode -eq 1 -and (Hash $target) -eq (Hash $old) -and !(Test-Path $backup)) 'actual helper: corrupted candidate rejected'
        }
        Get-Content "$script.log"
    }
} finally {
    # Wait only for our synthetic executable, not the installed ZapFast.
    Get-Process -Name zapfast -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq (Join-Path $dir 'ok\zapfast.exe') } | Wait-Process -Timeout 15
    Remove-Item -LiteralPath $dir -Recurse -Force
}
Write-Output 'All actual updater integration fixtures passed; real installation untouched.'
