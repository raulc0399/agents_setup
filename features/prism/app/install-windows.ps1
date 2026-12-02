# Builds the Prism desktop app on this PC and installs it for the current user, replacing the
# installed copy. The installer runs silently, so no setup window opens. Every run raises the
# patch number of the version (`version` in Cargo.toml and in src-tauri\tauri.conf.json; the
# build updates Cargo.lock) and prints the installed version at the end. A failed build puts
# the old version back; the installed copy is replaced only after the build succeeded.
# Usage: powershell -ExecutionPolicy Bypass -File app\install-windows.ps1
$ErrorActionPreference = 'Stop'

$AppDir = $PSScriptRoot
$AppProcess = 'prism-app'
$InstallerDir = Join-Path $AppDir 'target\release\bundle\nsis'
$InstallerPattern = 'Prism_*_x64-setup.exe'
$InstallDir = Join-Path $env:LOCALAPPDATA 'Prism'
$Installed = Join-Path $InstallDir "$AppProcess.exe"
$QuitTimeoutSeconds = 10
# The files that carry the version, relative to the app directory.
$VersionFiles = @('Cargo.toml', 'Cargo.lock', 'src-tauri\tauri.conf.json')

# Replaces the one line of `Path` that matches `Pattern` and fails otherwise.
function Set-Line($Path, $Pattern, $Line) {
    $lines = [System.IO.File]::ReadAllLines($Path)
    $found = @($lines | Where-Object { $_ -match $Pattern })
    if ($found.Count -ne 1) {
        throw "$Path has $($found.Count) lines matching $Pattern"
    }
    $changed = $lines | ForEach-Object { if ($_ -match $Pattern) { $Line } else { $_ } }
    [System.IO.File]::WriteAllText($Path, ($changed -join "`n") + "`n")
}

$step = 'start'
$replaced = 'not'
$backup = $null
$failed = $false
try {
    $step = 'check that this is Windows'
    if ($env:OS -ne 'Windows_NT') {
        throw 'this script installs the Windows build'
    }

    $step = 'read the version in Cargo.toml'
    $cargoToml = Join-Path $AppDir 'Cargo.toml'
    $versionLine = @([System.IO.File]::ReadAllLines($cargoToml) | Where-Object { $_ -match '^version = "\d+\.\d+\.\d+"$' })
    if ($versionLine.Count -ne 1) {
        throw "$cargoToml has $($versionLine.Count) version lines"
    }
    $oldVersion = $versionLine[0] -replace '^version = "(.*)"$', '$1'
    $parts = $oldVersion.Split('.')
    $newVersion = "$($parts[0]).$($parts[1]).$([int]$parts[2] + 1)"

    $step = "raise the version from $oldVersion to $newVersion"
    $backup = Join-Path ([System.IO.Path]::GetTempPath()) ([System.IO.Path]::GetRandomFileName())
    [void](New-Item -ItemType Directory -Path $backup)
    foreach ($file in $VersionFiles) {
        Copy-Item (Join-Path $AppDir $file) (Join-Path $backup (Split-Path $file -Leaf))
    }
    $oldPattern = [regex]::Escape($oldVersion)
    Set-Line $cargoToml "^version = `"$oldPattern`"$" "version = `"$newVersion`""
    Set-Line (Join-Path $AppDir 'src-tauri\tauri.conf.json') "^  `"version`": `"$oldPattern`",$" "  `"version`": `"$newVersion`","

    $step = 'build the installer'
    $buildStarted = Get-Date
    Push-Location (Join-Path $AppDir 'src-tauri')
    try {
        cargo tauri build
        if ($LASTEXITCODE -ne 0) {
            throw "cargo tauri build exited with $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }

    $step = "find the built installer in $InstallerDir"
    $installer = Get-ChildItem -Path $InstallerDir -Filter $InstallerPattern |
        Where-Object { $_.LastWriteTime -ge $buildStarted } |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $installer) {
        throw 'the build wrote no installer'
    }

    $step = 'quit the running Prism'
    $running = Get-Process -Name $AppProcess -ErrorAction SilentlyContinue
    if ($running) {
        $running | ForEach-Object { [void]$_.CloseMainWindow() }
        $running | Wait-Process -Timeout $QuitTimeoutSeconds
    }

    $step = "install into $InstallDir"
    $replaced = 'already'
    # /S: the NSIS installer runs without its window.
    $setup = Start-Process -FilePath $installer.FullName -ArgumentList '/S' -Wait -PassThru
    if ($setup.ExitCode -ne 0) {
        throw "the installer exited with $($setup.ExitCode)"
    }

    $step = 'check the installed app'
    if (-not (Test-Path $Installed)) {
        throw "$Installed is missing"
    }

    $step = 'read the installed version'
    $version = (Get-Item $Installed).VersionInfo.ProductVersion
    if (-not $version.StartsWith($newVersion)) {
        throw "$Installed carries version '$version', not $newVersion"
    }

    Write-Host "All done: $Installed is the new build, version $version."
} catch {
    # A version without an installed build is not kept.
    if ($backup -and $replaced -eq 'not') {
        foreach ($file in $VersionFiles) {
            Copy-Item (Join-Path $backup (Split-Path $file -Leaf)) (Join-Path $AppDir $file)
        }
    }
    Write-Host "ERROR: failed while: $step ($($_.Exception.Message)). The installed app was $replaced changed." -ForegroundColor Red
    $failed = $true
} finally {
    if ($backup) {
        Remove-Item -Recurse -Force $backup
    }
}
if ($failed) {
    exit 1
}
