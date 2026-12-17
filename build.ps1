[CmdletBinding()]
param([switch]$NoTidy, [switch]$NoRestart, [switch]$Dev, [switch]$Swap, [switch]$SwapApp, [switch]$SwapService, [string]$Root, [string]$Profile = 'release')

$ErrorActionPreference = 'Stop'

if ($Swap) {
    $release = Join-Path $Root ('target\' + $Profile)
    if ($SwapApp) {
        Get-Process winbattery-app -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 700
    }
    Get-Process winbattery-devlog -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 400
    $service = Get-Service WinBattery -ErrorAction SilentlyContinue
    $wasRunning = $service -and $service.Status -eq 'Running'
    if ($SwapService -and $wasRunning) {
        sc.exe stop WinBattery | Out-Null
        for ($i = 0; $i -lt 60; $i++) {
            if ((Get-Service WinBattery).Status -eq 'Stopped') { break }
            Start-Sleep -Milliseconds 500
        }
    }
    Get-ChildItem $release -Filter 'bg-*.exe' -File -ErrorAction SilentlyContinue |
        Where-Object { @('winbattery-app.exe', 'winbattery-service.exe') -notcontains $_.Name } |
        Remove-Item -Force -ErrorAction SilentlyContinue
    Get-ChildItem $release -Filter 'winbattery-devlog.stale-*.exe' -File -ErrorAction SilentlyContinue |
        Remove-Item -Force -ErrorAction SilentlyContinue
    if ($SwapService -and $wasRunning) {
        sc.exe start WinBattery | Out-Null
        for ($i = 0; $i -lt 40; $i++) {
            if ((Get-Service WinBattery).Status -eq 'Running') { break }
            Start-Sleep -Milliseconds 500
        }
    }
    if ($SwapApp) { Start-Process (Join-Path $release 'winbattery-app.exe') | Out-Null }
    exit 0
}

$root = $PSCommandPath | Split-Path -Parent
Set-Location $root
$buildProfile = if ($Dev) { 'debug' } else { 'release' }
$release = Join-Path $root ('target\' + $buildProfile)
$keep = @('winbattery-app.exe', 'winbattery-service.exe')
$replaceable = @('winbattery-app.exe', 'winbattery-service.exe', 'winbattery-devlog.exe')
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'

function Get-Hash($path) {
    if (Test-Path $path) { return (Get-FileHash $path -Algorithm SHA256).Hash }
    return ''
}

function Get-Owner($path) {
    $hit = Get-CimInstance Win32_Process -Filter "Name='winbattery-app.exe' OR Name='winbattery-service.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.ExecutablePath -eq $path } | Select-Object -First 1
    if ($hit) { return ('pid ' + $hit.ProcessId) }
    return ''
}

function Test-Locked($path) {
    try {
        $stream = [System.IO.File]::Open($path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
        $stream.Close()
        return $false
    } catch {
        return $true
    }
}

function Clear-DevOnlyViewer {
    if ($Dev) { return }
    $gone = @()
    foreach ($name in @('winbattery-devlog.exe', 'winbattery-devlog.d', 'winbattery_devlog.pdb')) {
        $path = Join-Path $release $name
        if (-not (Test-Path $path)) { continue }
        try {
            Remove-Item $path -Force -ErrorAction Stop
            $gone += $name
        } catch {
            Write-Host ('dev-only {0} is in use, kept' -f $name)
        }
    }
    if ($gone.Count -gt 0) { Write-Host ('tidy: removed dev-only {0} from the main build' -f ($gone -join ', ')) }
}

function Clear-StaleBinaries($when) {
    if (-not (Test-Path $release)) { return }
    $gone = @()
    $busy = @()
    @(Get-ChildItem $release -File -ErrorAction SilentlyContinue |
        Where-Object { $keep -notcontains $_.Name -and ($_.Name -like 'bg-*.exe' -or $_.Name -like '*.stale-*.exe') }) |
        ForEach-Object {
            $file = $_
            try {
                Remove-Item $file.FullName -Force -ErrorAction Stop
                $gone += $file.Name
            } catch {
                $owner = Get-Owner $file.FullName
                if (-not $owner) { $owner = 'in use' }
                $busy += ($file.Name + ' (' + $owner + ')')
            }
        }
    if ($gone.Count -gt 0) { Write-Host ('tidy {0}: removed {1}' -f $when, ($gone -join ', ')) }
    if ($busy.Count -gt 0) { Write-Host ('tidy {0}: still running, kept for the restart: {1}' -f $when, ($busy -join ', ')) }
}

function Clear-RunArtifacts {
    $patterns = @('*.log', '*.err', '*.err.txt', 'app-stdout.txt', 'app-stderr.txt', 'status*.json', 'once.json', 'restore.json', 'diag.json', 'probe-elevated.json', 'probe-output.txt')
    $gone = @()
    foreach ($pattern in $patterns) {
        Get-ChildItem $root -Filter $pattern -File -ErrorAction SilentlyContinue | ForEach-Object {
            Remove-Item $_.FullName -Force -ErrorAction SilentlyContinue
            $gone += $_.Name
        }
    }
    if ($gone.Count -gt 0) { Write-Host ('tidy: removed {0} run artifacts' -f $gone.Count) }
}

function Move-LockedAside($name) {
    $path = Join-Path $release $name
    if (-not (Test-Path $path)) { return $false }
    if (-not (Test-Locked $path)) { return $false }
    $aside = Join-Path $release ($name -replace '\.exe$', ('.stale-' + $stamp + '.exe'))
    Move-Item $path $aside -Force
    Write-Host ('locked: {0} is running, moved aside as {1}' -f $name, (Split-Path -Leaf $aside))
    return $true
}

if (-not $NoTidy) {
    Clear-RunArtifacts
    Clear-StaleBinaries 'before'
}

$before = @{}
foreach ($name in $keep) { $before[$name] = Get-Hash (Join-Path $release $name) }

function Invoke-CargoStep([string[]]$arguments) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $text = (& cargo @arguments 2>&1 | Out-String)
    $code = $LASTEXITCODE
    $ErrorActionPreference = $previous
    return @{ Code = $code; Text = $text }
}

function Invoke-Gates {
    foreach ($arguments in @(
        @('fmt', '--all', '--check'),
        @('clippy', '--workspace', '--locked', '--all-targets', '--', '-D', 'warnings'),
        @('clippy', '--workspace', '--locked', '--all-targets', '--all-features', '--', '-D', 'warnings'),
        @('test', '--workspace', '--locked'),
        @('test', '--workspace', '--locked', '--all-features')
    )) {
        $result = Invoke-CargoStep $arguments
        if ($result.Code -ne 0) {
            ($result.Text -split "`r?`n" | Select-Object -Last 30) | ForEach-Object { Write-Host $_ }
            return $result.Code
        }
    }
    return 0
}

$gateCode = Invoke-Gates
if ($gateCode -ne 0) { exit $gateCode }

function Invoke-Build {
    $buildArgs = @('build', '--locked')
    if ($Dev) {
        $buildArgs += @('-p', 'winbattery-app', '-p', 'winbattery-service', '--features', 'winbattery-app/dev-logs,winbattery-service/dev-logs')
    } else {
        $buildArgs += '--release'
    }
    return Invoke-CargoStep $buildArgs
}

$attempt = Invoke-Build
$code = $attempt.Code
if ($code -ne 0 -and $attempt.Text -match 'failed to remove file|Access is denied') {
    $lockedHit = $false
    foreach ($name in $replaceable) { if (Move-LockedAside $name) { $lockedHit = $true } }
    if ($lockedHit) {
        $attempt = Invoke-Build
        $code = $attempt.Code
    }
}
($attempt.Text -split "`r?`n") | Where-Object { $_ -match 'Finished|^error' } | ForEach-Object { Write-Host $_ }
if ($code -ne 0) {
    ($attempt.Text -split "`r?`n" | Select-Object -Last 12) | ForEach-Object { Write-Host $_ }
}
if ($Dev -and $code -eq 0) {
    foreach ($name in $keep) {
        $marker = if ($name -eq 'winbattery-service.exe') { 'service-dev.log' } else { 'app-dev.log' }
        $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Join-Path $release $name)))
        if (-not $text.Contains($marker)) {
            Write-Host ('dev build check failed: {0} was built without dev-logs' -f $name)
            $code = 1
        }
    }
}

if (-not $NoTidy) {
    Clear-StaleBinaries 'after'
    Clear-DevOnlyViewer
}

$changed = @{}
foreach ($name in $keep) { $changed[$name] = (Get-Hash (Join-Path $release $name)) -ne $before[$name] }
$appCopies = @(Get-ChildItem $release -Filter 'winbattery-app.*.exe' -File -ErrorAction SilentlyContinue | Where-Object { $_.Name -ne 'winbattery-app.exe' })
$staleService = @(Get-ChildItem $release -Filter 'winbattery-service.stale-*.exe' -File -ErrorAction SilentlyContinue).Count -gt 0
if ($staleService) { Write-Host 'a previous swap was left pending: the service runs a renamed image' }
$restartApp = ($changed['winbattery-app.exe'] -or ($appCopies.Count -gt 0)) -and (Get-Process winbattery-app -ErrorAction SilentlyContinue)
$service = Get-Service WinBattery -ErrorAction SilentlyContinue
$restartService = ($changed['winbattery-service.exe'] -or $staleService) -and ($service -and $service.Status -eq 'Running')

if ($code -eq 0 -and ($restartApp -or $restartService)) {
    if ($NoRestart) {
        Write-Host ('restart needed (app: {0}, service: {1}) but -NoRestart was passed' -f [bool]$restartApp, [bool]$restartService)
    } else {
        $what = @()
        if ($restartApp) { $what += 'window' }
        if ($restartService) { $what += 'service' }
        Write-Host ('restarting the {0} from the fresh build (one elevation prompt)' -f ($what -join ' and '))
        $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $PSCommandPath, '-Swap', '-Root', $root, '-Profile', $buildProfile)
        if ($restartApp) { $arguments += '-SwapApp' }
        if ($restartService) { $arguments += '-SwapService' }
        $helper = Start-Process powershell -Verb RunAs -ArgumentList $arguments -PassThru
        if ($helper) {
            $null = $helper.WaitForExit(120000)
            if (-not $helper.HasExited) { Write-Host 'the elevated swap is still running; this build returns anyway' }
        } else {
            Write-Host 'elevation was declined, the running programs still use the previous build'
        }
    }
}

if ($Dev -and $code -eq 0) {
    $viewer = Join-Path $release 'winbattery-devlog.exe'
    if (Test-Path -LiteralPath $viewer) {
        Start-Process -FilePath $viewer | Out-Null
        Write-Host 'development log console opened (closing it does not stop the app or service)'
    } else {
        Write-Host 'development log viewer was not built; the app opens it on start when present'
    }
}

exit $code
