param([string]$PackageDirectory = $PSScriptRoot, [switch]$CheckOnly)
# Update the registered runtime in place; never install services or alter policy.
$ErrorActionPreference = 'Stop'
$package = (Resolve-Path $PackageDirectory).Path
$manifest = Get-Content (Join-Path $package 'manifest.json') -Raw | ConvertFrom-Json
$names = @('yalis.exe', 'yalis-windows-session.exe', 'yalis-audio-worker.exe')
$files = @($manifest.files.PSObject.Properties.Name | Sort-Object)
$expected = @($names + 'update-windows.ps1' | Sort-Object)
if ($manifest.schema -ne 1 -or $manifest.project -ne 'YALIS' -or $manifest.platform -ne 'windows' -or
    (Compare-Object $files $expected)) { throw 'Unrecognized YALIS Windows package' }
foreach ($name in $files) {
    $file = Join-Path $package $name
    if ((Get-Item $file).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Package contains a link' }
    if ((Get-FileHash $file -Algorithm SHA256).Hash.ToLowerInvariant() -ne $manifest.files.$name) {
        throw "Package hash mismatch: $name"
    }
}
$service = Get-CimInstance Win32_Service -Filter "Name='Yalis'"
if (-not $service -or $service.PathName -notmatch '^"([^"]+\\yalis-windows-session\.exe)" --service --application$') {
    throw 'Expected the existing YALIS application service; leave other services untouched'
}
$image = $Matches[1]
$root = Split-Path $image
$ui = Join-Path $root 'yalis.exe'
if ($CheckOnly) {
    [pscustomobject]@{ package_valid = $true; runtime = $root; revision = $manifest.revision } | ConvertTo-Json -Compress
    exit 0
}
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run the YALIS update from an Administrator PowerShell'
}
$stage = Join-Path $root '.staged'
$rollback = Join-Path $root '.rollback'
New-Item -ItemType Directory $stage -Force | Out-Null
New-Item -ItemType Directory $rollback -Force | Out-Null
foreach ($name in $names) { Copy-Item (Join-Path $package $name) (Join-Path $stage $name) -Force }
$wasRunning = $service.State -eq 'Running'
$uiProcesses = @(Get-CimInstance Win32_Process | Where-Object ExecutablePath -eq $ui)
$wasUi = $uiProcesses.Count -gt 0
$replaced = $false
$stopped = $false
$canRestore = $true
try {
    Stop-Service Yalis
    (Get-Service Yalis).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(8))
    $stopped = $true
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $children = @(Get-CimInstance Win32_Process | Where-Object ExecutablePath -eq $image)
        if ($children.Count -eq 0) { break }
        Start-Sleep -Milliseconds 100
    } while ($clock.Elapsed.TotalSeconds -lt 8)
    if ($children.Count -ne 0) {
        $canRestore = $false
        throw 'Owned helper exit unconfirmed; update refused, no second owner started'
    }
    # The native tray supervises a rendering child. Ask it to quit before any
    # fallback termination, so killing a renderer cannot race an automatic retry.
    if ($wasUi) {
        $quit = Start-Process -FilePath $ui -ArgumentList '--quit' -WindowStyle Hidden -PassThru
        if (-not $quit.WaitForExit(2000)) { $quit.Kill() }
        $clock.Restart()
        do {
            $uiProcesses = @(Get-CimInstance Win32_Process | Where-Object ExecutablePath -eq $ui)
            if ($uiProcesses.Count -eq 0) { break }
            Start-Sleep -Milliseconds 100
        } while ($clock.Elapsed.TotalSeconds -lt 5)
    }
    foreach ($process in $uiProcesses) {
        $owned = Get-Process -Id $process.ProcessId -ErrorAction SilentlyContinue
        if ($owned -and $owned.Path -eq $ui) {
            Stop-Process -Id $owned.Id
            $owned.WaitForExit(4000) | Out-Null
            if (-not $owned.HasExited) { throw 'Owned UI exit unconfirmed' }
        }
    }
    # Audio owns only its own session process; input helpers were handled above.
    $audioPath=Join-Path $root 'yalis-audio-worker.exe'
    foreach($audio in @(Get-CimInstance Win32_Process | Where-Object ExecutablePath -eq $audioPath)) {
        $owned=Get-Process -Id $audio.ProcessId -ErrorAction SilentlyContinue
        if($owned -and $owned.Path -eq $audioPath) {
            Stop-Process -Id $owned.Id
            $owned.WaitForExit(4000)|Out-Null
            if(-not $owned.HasExited){throw 'Owned audio helper exit unconfirmed'}
        }
    }
    foreach ($name in $names) {
        if (Test-Path (Join-Path $root $name)) { Copy-Item (Join-Path $root $name) (Join-Path $rollback $name) -Force }
        elseif (Test-Path (Join-Path $rollback $name)) { Remove-Item (Join-Path $rollback $name) }
    }
    if (Test-Path (Join-Path $root 'manifest.json')) {
        Copy-Item (Join-Path $root 'manifest.json') (Join-Path $rollback 'manifest.json') -Force
    }
    $replaced = $true
    foreach ($name in $names) {
        Move-Item (Join-Path $stage $name) (Join-Path $root $name) -Force
        if ((Get-FileHash (Join-Path $root $name)).Hash.ToLowerInvariant() -ne $manifest.files.$name) {
            throw "Installed hash mismatch: $name"
        }
    }
    Copy-Item (Join-Path $package 'manifest.json') (Join-Path $root 'manifest.json') -Force
    if ($wasRunning) { Start-Service Yalis }
} catch {
    $failure = $_
    if ($replaced) {
        Stop-Service Yalis
        (Get-Service Yalis).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(8))
        $clock.Restart()
        do {
            $children = @(Get-CimInstance Win32_Process | Where-Object ExecutablePath -eq $image)
            if ($children.Count -eq 0) { break }
            Start-Sleep -Milliseconds 100
        } while ($clock.Elapsed.TotalSeconds -lt 8)
        if ($children.Count -ne 0) {
            $canRestore = $false
            throw 'Failed-update helper exit unconfirmed; no rollback or second owner started'
        }
        foreach ($name in $names) {
            if (Test-Path (Join-Path $rollback $name)) { Copy-Item (Join-Path $rollback $name) (Join-Path $root $name) -Force }
            elseif (Test-Path (Join-Path $root $name)) { Remove-Item (Join-Path $root $name) }
        }
        if (Test-Path (Join-Path $rollback 'manifest.json')) {
            Copy-Item (Join-Path $rollback 'manifest.json') (Join-Path $root 'manifest.json') -Force
        } else { Remove-Item (Join-Path $root 'manifest.json') -ErrorAction SilentlyContinue }
    }
    if ($stopped -and $wasRunning -and $canRestore) { Start-Service Yalis }
    throw $failure
} finally {
    if ($wasUi -and $canRestore -and -not (Get-CimInstance Win32_Process | Where-Object ExecutablePath -eq $ui)) {
        # Use the interactive Explorer shell so the tray remains unelevated.
        $shell = New-Object -ComObject Shell.Application
        $desktopHandle = 0
        $desktop = $shell.Windows().FindWindowSW(0, 0, 8, [ref]$desktopHandle, 1)
        $desktop.Document.Application.ShellExecute($ui, '--minimized', '', 'open', 1)
    }
}
Write-Output 'YALIS updated in place. One rollback retained; identity, settings, firewall and startup preserved.'
