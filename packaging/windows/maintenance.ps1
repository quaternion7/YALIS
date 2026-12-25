param([Parameter(Mandatory)][ValidateSet('Install','Rollback','Uninstall')][string]$Action)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'YALIS'
$data = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'YALIS'
$ui = Join-Path $root 'yalis.exe'
$image = Join-Path $root 'yalis-windows-session.exe'
$serviceCommand = '"{0}" --service --application' -f $image
$link = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'YALIS.lnk'
$arp = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\YALIS'
$native = @('yalis.exe','yalis-windows-session.exe','yalis-audio-worker.exe')
$payload = @($native + 'maintenance.ps1' + 'yalis.ico')
$owned = @($payload + 'install.json' + 'Uninstall.exe')
$previous = Join-Path $root '.previous'

function Assert-Plain($Path) {
    $entry = Get-Item -LiteralPath $Path -Force
    if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected link at $Path" }
}

function Get-Inventory($Directory) {
    Assert-Plain $Directory
    foreach ($name in $owned) { Assert-Plain (Join-Path $Directory $name) }
    $manifest = Get-Content -Raw -LiteralPath (Join-Path $Directory 'install.json') | ConvertFrom-Json
    $expected = $payload
    $notice = Join-Path $Directory 'THIRD-PARTY.txt'
    if (Test-Path -LiteralPath $notice) { Assert-Plain $notice; $expected += 'THIRD-PARTY.txt' }
    if ($manifest.project -ne 'YALIS' -or $manifest.revision -notmatch '^[0-9a-f]{40,64}$' -or
        (Compare-Object @($manifest.files.PSObject.Properties.Name) $expected)) { throw 'Invalid install inventory' }
    foreach ($name in $expected) {
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $Directory $name)).Hash
        if ($hash -ne $manifest.files.$name) { throw "Verification failed for $name" }
    }
    return $manifest
}

function Copy-Payload($From,$To) {
    $notice = Join-Path $From 'THIRD-PARTY.txt'
    $destination = Join-Path $To 'THIRD-PARTY.txt'
    if (Test-Path -LiteralPath $notice) { [IO.File]::Copy($notice,$destination,$true) }
    elseif (Test-Path -LiteralPath $destination) { [IO.File]::Delete($destination) }
    foreach ($name in $owned) {
        [IO.File]::Copy((Join-Path $From $name),(Join-Path $To $name),$true)
    }
}

function Remove-Payload($Directory) {
    Assert-Plain $Directory
    foreach ($name in ($owned + 'THIRD-PARTY.txt')) {
        $path = Join-Path $Directory $name
        if (Test-Path -LiteralPath $path) { Assert-Plain $path; [IO.File]::Delete($path) }
    }
}

function Initialize-State {
    if ([IO.Directory]::Exists($data)) {
        Assert-Plain $data
        # Existing state belongs to the service. It validates the owner, DACL,
        # credentials and configuration before reporting ready.
        return
    }
    $scratch = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) ('YALIS-init-'+[guid]::NewGuid().ToString('N'))
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetSecurityDescriptorSddlForm('O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)')
    [IO.Directory]::CreateDirectory($scratch,$acl) | Out-Null
    try {
        $seed = Join-Path $scratch 'seed'
        & $image --initialize $seed
        if ($LASTEXITCODE) { throw 'Identity initialization failed' }
        foreach ($name in 'settings.toml','certificate.der','private-key.der') {
            [IO.File]::Move((Join-Path $seed $name),(Join-Path $scratch $name))
        }
        [IO.Directory]::Delete($seed)
        [IO.Directory]::Move($scratch,$data)
    } finally {
        if ([IO.Directory]::Exists($scratch)) { Remove-Item -Recurse -LiteralPath $scratch -Force }
    }
}

function Get-OwnedService {
    $instance = Get-CimInstance Win32_Service -Filter "Name='Yalis'"
    if ($instance -and ($instance.PathName -ne $serviceCommand -or $instance.StartName -ne 'LocalSystem')) {
        throw 'Another YALIS service is registered. Its configuration and installation were left in place.'
    }
    return $instance
}

function Get-Owners {
    Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -in @($ui,$image,(Join-Path $root 'yalis-audio-worker.exe')) }
}

function Stop-Owners {
    $registered = Get-OwnedService
    if ($registered -and $registered.State -ne 'Stopped') {
        Stop-Service Yalis
        (Get-Service Yalis).WaitForStatus('Stopped',[TimeSpan]::FromSeconds(15))
    }
    $owners = @(Get-Owners)
    if (@($owners | Where-Object ExecutablePath -eq $ui).Count) {
        $quit = Start-Process $ui '--quit' -PassThru
        if (-not $quit.WaitForExit(5000)) { throw 'Tray quit timed out' }
    }
    for ($i=0; $i -lt 50; $i++) {
        if (-not @(Get-Owners).Count) { return }
        Start-Sleep -Milliseconds 150
    }
    throw 'A YALIS helper is still running. Close its session and retry.'
}

function Start-Healthy {
    Start-Service Yalis
    (Get-Service Yalis).WaitForStatus('Running',[TimeSpan]::FromSeconds(10))
    # Application service reports Running only after state, identity and IPC are ready.
    # Setup may run outside the interactive console that is allowed to use the tray pipe.
}

function Remove-ServiceRegistration {
    if (Get-OwnedService) {
        & "$env:SystemRoot\System32\sc.exe" delete Yalis | Out-Null
        if ($LASTEXITCODE) { throw 'Could not remove YALIS service' }
    }
}

function Firewall($Remove, $CheckOnly = $false) {
    foreach ($exe in @('yalis-windows-session.exe','yalis-audio-worker.exe')) {
        $name = "YALIS-$exe-Private"
        $path = Join-Path $root $exe
        $rule = Get-NetFirewallRule -Name $name -ErrorAction SilentlyContinue
        if ($rule) {
            $app = ($rule | Get-NetFirewallApplicationFilter).Program
            if ([Environment]::ExpandEnvironmentVariables($app) -ne $path -or $rule.Group -ne 'YALIS') {
                throw "Conflicting firewall rule: $name"
            }
            if ($Remove -and -not $CheckOnly) { $rule | Remove-NetFirewallRule }
        } elseif (-not $Remove -and -not $CheckOnly) {
            New-NetFirewallRule -Name $name -DisplayName $name -Group 'YALIS' -Program $path -Action Allow `
                -Direction Inbound -Protocol UDP -Profile Private -RemoteAddress LocalSubnet | Out-Null
        }
    }
}

function Register-App($Manifest) {
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
    $shortcut.TargetPath = $ui
    $shortcut.IconLocation = Join-Path $root 'yalis.ico'
    $shortcut.Save()
    New-Item $arp -Force | Out-Null
    $values = @{DisplayName='YALIS'; DisplayVersion=$Manifest.version; InstallLocation=$root;
        DisplayIcon=(Join-Path $root 'yalis.ico'); UninstallString=('"'+(Join-Path $root 'Uninstall.exe')+'"')}
    foreach ($name in $values.Keys) { New-ItemProperty $arp $name -Value $values[$name] -PropertyType String -Force | Out-Null }
    foreach ($name in 'NoModify','NoRepair') { New-ItemProperty $arp $name -Value 1 -PropertyType DWord -Force | Out-Null }
}

function Unregister-App {
    Firewall $true
    Remove-ServiceRegistration
    if (Test-Path $arp) { Remove-Item $arp }
    if (Test-Path -LiteralPath $link) { [IO.File]::Delete($link) }
    $run='HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    if ((Test-Path $run) -and (Get-Item $run).GetValue('YALIS') -eq ('"'+$ui+'" --minimized')) {
        Remove-ItemProperty $run YALIS
    }
}

function Invoke-Maintenance {
    if (-not [Environment]::Is64BitProcess) { throw '64-bit PowerShell required' }
    $service = Get-OwnedService
    $installed = Test-Path -LiteralPath (Join-Path $root 'install.json')
    if (Test-Path -LiteralPath $root) {
        Assert-Plain $root
        if (-not $installed -and @(Get-ChildItem -LiteralPath $root -Force).Count) { throw 'Unrecognized installation directory' }
    }
    if (Test-Path -LiteralPath (Join-Path $root 'state')) { throw 'Existing legacy state folder in the installation directory' }
    Firewall $false $true
    if ($installed) { $old = Get-Inventory $root }
    if (-not $installed -and $service) { throw 'Unmanaged service installation' }
    if (Test-Path $arp) {
        if (-not $installed -or (Get-ItemProperty $arp).InstallLocation -ne $root) { throw 'Conflicting installed application' }
    }
    if (Test-Path -LiteralPath $link) {
        $target=(New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath
        if (-not $installed -or $target -ne $ui) { throw 'Conflicting Start menu shortcut' }
    }
    if (Test-Path -LiteralPath $previous) {
        $null = Get-Inventory $previous
        if (@(Get-ChildItem -LiteralPath $previous -Force | Where-Object Name -notin ($owned + 'THIRD-PARTY.txt')).Count) {
            throw 'Unexpected files in the previous installation'
        }
    }
    if ($Action -eq 'Uninstall') {
        if (-not $installed) { throw 'Missing installation inventory' }
        Stop-Owners
        Unregister-App
        [IO.File]::Delete((Join-Path $root 'update-result'))
        if (Test-Path $previous) { Remove-Payload $previous; [IO.Directory]::Delete($previous) }
        Remove-Payload $root
        if (-not @(Get-ChildItem -LiteralPath $root -Force).Count) { [IO.Directory]::Delete($root) }
        return
    }
    $from = if ($Action -eq 'Rollback') { $previous } else { $PSScriptRoot }
    $new = Get-Inventory $from
    $wasRunning = $service -and $service.State -eq 'Running'
    $wasOpen = $installed -and @(Get-Owners | Where-Object ExecutablePath -eq $ui).Count -gt 0
    [IO.Directory]::CreateDirectory($root) | Out-Null
    $transaction = Join-Path $root ('stage-'+[guid]::NewGuid().ToString('N'))
    [IO.Directory]::CreateDirectory($transaction) | Out-Null
    $backup = Join-Path $transaction 'backup'
    $priorPrevious = Join-Path $transaction 'prior'
    $handoff = $installed -and $wasRunning
    $changed = $false
    $recoverable = $true
    try {
        Copy-Payload $from $transaction
        $null = Get-Inventory $transaction
        if ($installed) {
            [IO.Directory]::CreateDirectory($backup) | Out-Null
            Copy-Payload $root $backup
            $null = Get-Inventory $backup
        }
        if ($handoff) {
            [IO.File]::Delete((Join-Path $data 'update-intent.json'))
            [IO.File]::WriteAllText((Join-Path $data 'update-request'), '')
        }
        try { Stop-Owners } catch {
            if ($wasRunning -and (Get-Service Yalis).Status -eq 'Stopped') { Start-Healthy }
            throw
        }
        $changed = $true
        Copy-Payload $transaction $root
        $null = Get-Inventory $root
        Initialize-State
        if (-not $service) { New-Service -Name Yalis -DisplayName YALIS -BinaryPathName $serviceCommand -StartupType Manual | Out-Null }
        Firewall $false
        if ($wasRunning -or -not $installed) { Start-Healthy }
        Register-App $new
        if ($installed -and ((Get-FileHash "$backup\install.json").Hash -ne (Get-FileHash "$root\install.json").Hash)) {
            if (Test-Path $previous) { [IO.Directory]::Move($previous,$priorPrevious) }
            [IO.Directory]::Move($backup,$previous)
        }
    } catch {
        $failure=$_
        if ($changed) {
            $recoverable=$false
            Stop-Owners
            if ($installed) {
                Copy-Payload $backup $root
                Register-App $old
                if ($wasRunning) { Start-Healthy }
                if (Test-Path $priorPrevious) { [IO.Directory]::Move($priorPrevious,$previous) }
            } else { Unregister-App; Remove-Payload $root }
            $recoverable=$true
        }
        throw $failure
    } finally {
        if ($handoff) {
            [IO.File]::Delete((Join-Path $data 'update-request'))
            [IO.File]::Delete((Join-Path $data 'update-intent.json'))
        }
        if ($recoverable) {
            Remove-Item -LiteralPath $transaction -Recurse -Force
            if ($wasOpen -and $changed) {
                Start-Process "$env:SystemRoot\explorer.exe" ('"'+$link+'"')
            }
        }
    }
}

try {
    $mutex = New-Object Threading.Mutex($false,'Global\YALIS-Desktop-Maintenance')
    if (-not $mutex.WaitOne(0)) { throw 'Another installation is running' }
    try { Invoke-Maintenance } finally { $mutex.ReleaseMutex(); $mutex.Dispose() }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
