# Installs, updates and removes the built installer on this machine, for CI.
# Do not run it on a computer where KomikDex is in use: it closes and removes it.
param(
    [Parameter(Mandatory)] [string] $Installer,
    [Parameter(Mandatory)] [string] $Version
)
$ErrorActionPreference = 'Stop'

$program = Join-Path $env:LOCALAPPDATA 'Programs\KomikDex'
$data = Join-Path $env:LOCALAPPDATA 'KomikDex'
$app = Join-Path $program 'komikdex-desktop.exe'
$setupLog = Join-Path ([IO.Path]::GetTempPath()) 'komikdex-setup.log'
$silent = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
# No test may reach the real website.
$env:KDX_API = 'http://127.0.0.1:9'

function Assert([bool] $condition, [string] $what) {
    if (-not $condition) { throw "FAILED: $what" }
    Write-Host "ok: $what"
}

# Start-Process -Wait would also wait for the app the installer starts.
function Start-Watched([string] $file, [string[]] $arguments) {
    $process = Start-Process -FilePath $file -ArgumentList $arguments -PassThru
    $null = $process.Handle # without this the exit code is lost
    $process
}

function Assert-Success($process, [string] $what) {
    Assert ($process.WaitForExit(180000)) "$what finishes"
    Assert ($process.ExitCode -eq 0) "$what succeeds (exit code $($process.ExitCode))"
}

function Wait-AppWindow {
    foreach ($i in 1..120) {
        $found = Get-Process komikdex-desktop -ErrorAction SilentlyContinue |
            Where-Object { $_.MainWindowTitle -eq 'KomikDex Desktop' } |
            Select-Object -First 1
        if ($found) { return $found }
        Start-Sleep -Milliseconds 500
    }
    Get-Process komikdex-desktop -ErrorAction SilentlyContinue |
        Format-Table Id, MainWindowTitle | Out-String | Write-Host
    throw 'FAILED: the window did not appear'
}

function Close-App($process) {
    Assert ($process.CloseMainWindow()) 'the window takes the close request'
    Assert ($process.WaitForExit(30000)) 'the app closes'
}

# The settings of the app, which nobody clicks here. Python comes with the runner.
function Set-Setting([string] $key, [string] $value) {
    $code = "import os, sqlite3, sys; db = sqlite3.connect(sys.argv[1]); " +
        "db.execute('INSERT OR REPLACE INTO library_settings VALUES (?, ?)', (sys.argv[2], os.environ['SMOKE_VALUE'])); db.commit()"
    # Not as an argument, where quotes may be lost.
    $env:SMOKE_VALUE = $value
    & python -c $code (Join-Path $data 'uploads.db') $key
    Assert ($LASTEXITCODE -eq 0) "the setting $key is written"
}

function Get-Setting([string] $key) {
    $code = "import sqlite3, sys; db = sqlite3.connect(sys.argv[1]); " +
        "print(*db.execute('SELECT value FROM library_settings WHERE key = ?', sys.argv[2:]).fetchone() or [''])"
    & python -c $code (Join-Path $data 'uploads.db') $key
}

$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$taskName = "KomikDex Cadangan Otomatis $sid"

function Get-BackupTask { Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue }

function Wait-BackupTask([bool] $there, [string] $what) {
    foreach ($i in 1..60) {
        if ([bool] (Get-BackupTask) -eq $there) { break }
        Start-Sleep -Milliseconds 500
    }
    Assert ([bool] (Get-BackupTask) -eq $there) $what
}

function Assert-BackupTask([string] $when) {
    $task = Get-BackupTask
    Assert ($task.Actions[0].Execute -eq $app) "$when the task runs the installed app"
    Assert ($task.Actions[0].Arguments -eq '--cadangkan-otomatis') "$when it runs it without a window"
    Assert ($task.Principal.LogonType -eq 'Interactive') "$when it stores no password"
    Assert ($task.Principal.RunLevel -eq 'Limited') "$when it needs no administrator"
}

# Runs the task the way its time would, and returns how the app ended.
function Invoke-BackupTask {
    $before = (Get-ScheduledTaskInfo -TaskName $taskName).LastRunTime
    Start-Sleep -Seconds 1
    Start-ScheduledTask -TaskName $taskName
    foreach ($i in 1..60) {
        Start-Sleep -Milliseconds 500
        $info = Get-ScheduledTaskInfo -TaskName $taskName
        if ($info.LastRunTime -ne $before -and (Get-BackupTask).State -eq 'Ready') { return $info.LastTaskResult }
    }
    # Such a task needs the desktop of the person, which a runner may not have.
    Write-Host 'NOT TESTED: this machine did not run the task; its command is run instead'
    Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    $action = (Get-BackupTask).Actions[0]
    $process = Start-Watched $action.Execute @($action.Arguments)
    Assert ($process.WaitForExit(60000)) 'the command of the task ends'
    $process.ExitCode
}

try {
    New-Item -ItemType Directory -Force $data | Out-Null
    Set-Content (Join-Path $data 'smoke-marker.txt') 'keep me'

    Assert-Success (Start-Watched $Installer ($silent + "/LOG=$setupLog")) 'installing'
    foreach ($file in $app, (Join-Path $program 'unins000.exe')) {
        Assert (Test-Path $file) "$file exists"
    }
    $shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\KomikDex.lnk'
    Assert (Test-Path $shortcut) 'the Start menu has a shortcut'
    Assert ((Get-Item $app).VersionInfo.ProductVersion.Trim() -eq $Version) "the app is version $Version"
    Assert ((Get-Item $Installer).VersionInfo.ProductVersion.Trim() -eq $Version) "the installer is version $Version"
    $kdxExe = 'target\release\kdx.exe'
    $kdx = & $kdxExe --version
    Assert ($kdx -eq "kdx $Version") "kdx says '$kdx'"
    foreach ($file in $app, $kdxExe) {
        Assert (-not (Select-String -Path $file -Pattern 'VCRUNTIME140' -Quiet)) "$file needs no Visual C++ runtime"
    }
    Assert (-not (Get-Process komikdex-desktop -ErrorAction SilentlyContinue)) 'installing silently does not open the app'

    # The update: the app is still open when the installer starts.
    Start-Process -FilePath $app
    $running = Wait-AppWindow

    # Open for longer than the installer waits: it gives up and changes nothing.
    # A removed shortcut shows whether it wrote any.
    Remove-Item $shortcut
    $refused = Start-Watched $Installer ($silent + '/RELAUNCH=1' + "/LOG=$setupLog")
    Assert ($refused.WaitForExit(180000)) 'an update of an app that stays open ends'
    Assert ($refused.ExitCode -ne 0) "it fails (exit code $($refused.ExitCode))"
    Assert (-not $running.HasExited) 'the open app is left alone'
    Assert (-not (Test-Path $shortcut)) 'no file was changed'

    $update = Start-Watched $Installer ($silent + '/RELAUNCH=1' + "/LOG=$setupLog")
    Assert (-not $update.WaitForExit(10000)) 'the update waits for the open app'
    Assert (-not $running.HasExited) 'the update leaves the open app alone'
    Close-App $running
    Assert-Success $update 'updating'
    $relaunched = Wait-AppWindow
    Assert ($relaunched.Id -ne $running.Id) 'the update opens the app again'
    Assert (Test-Path $shortcut) 'the update puts the files back'
    Close-App $relaunched

    # Backups that start by themselves. Nobody is signed in, so nothing is sent.
    Assert (-not (Get-BackupTask)) 'without a schedule there is no task'
    $folder = Join-Path ([IO.Path]::GetTempPath()) 'komikdex cadangan'
    New-Item -ItemType Directory -Force $folder | Out-Null
    Set-Setting 'backup_folder' $folder
    # Always due, but not started by Windows itself during this test.
    $minute = ((Get-Date).Minute + 30) % 60
    Set-Setting 'backup_plan' "{`"every`":`"Day`",`"hour`":0,`"minute`":$minute}"
    Start-Process -FilePath $app
    $running = Wait-AppWindow
    Wait-BackupTask $true 'the app makes the task'
    Assert-BackupTask 'at first'
    Assert ((Invoke-BackupTask) -eq 0) 'the task leaves the backup to the open app'
    Assert (-not (Get-Setting 'backup_log')) 'it did nothing itself'
    Close-App $running
    Assert ((Invoke-BackupTask) -eq 1) 'with the app closed the task tries the backup'
    Assert ((Get-Setting 'backup_log') -match 'masuk lagi') 'it keeps why that failed'
    Assert (-not (Get-Process komikdex-desktop -ErrorAction SilentlyContinue)) 'no app is left open'

    # An update waits for a backup without a window, and no other one starts.
    $busy = [Threading.Mutex]::new($false, 'KomikDexDesktop.Background')
    try {
        $update = Start-Watched $Installer ($silent + "/LOG=$setupLog")
        Assert (-not $update.WaitForExit(8000)) 'the update waits for the running backup'
        $other = Start-Watched $app @('--cadangkan-otomatis')
        Assert ($other.WaitForExit(5000) -and $other.ExitCode -eq 0) 'a backup does not start during an update'
    }
    finally { $busy.Dispose() }
    Assert-Success $update 'updating after the backup'
    Assert-BackupTask 'after an update'

    # It fails after the app closed: the person still gets the app back.
    # Held the way a virus scanner may do it: it can be run, but not replaced.
    $held = [IO.File]::Open($app, 'Open', 'Read', 'Read')
    try {
        $failed = Start-Watched $Installer ($silent + '/RELAUNCH=1' + "/LOG=$setupLog")
        Assert ($failed.WaitForExit(180000)) 'an update that cannot write ends'
        Assert ($failed.ExitCode -ne 0) "it fails (exit code $($failed.ExitCode))"
    }
    finally { $held.Dispose() }
    Close-App (Wait-AppWindow)

    Assert-Success (Start-Watched (Join-Path $program 'unins000.exe') $silent) 'removing'
    foreach ($i in 1..60) {
        if (-not (Test-Path $app)) { break }
        Start-Sleep -Milliseconds 500
    }
    Assert (-not (Test-Path $app)) 'the app is removed'
    Assert (-not (Test-Path $shortcut)) 'the shortcut is removed'
    Wait-BackupTask $false 'the task is removed'
    Assert (Test-Path (Join-Path $data 'smoke-marker.txt')) 'the data is kept'
}
catch {
    foreach ($log in $setupLog, (Join-Path $data 'log\komikdex.log')) {
        if (Test-Path $log) {
            Write-Host "----- $log"
            Get-Content $log -Tail 80 | Write-Host
        }
    }
    Get-Process komikdex-desktop -ErrorAction SilentlyContinue | Stop-Process -Force
    throw
}
